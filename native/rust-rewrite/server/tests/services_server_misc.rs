//! What a client observes from the `server_misc` family, in temp directories
//! only. Nothing here reaches the network: the npm registry, the usage rate
//! table and the OTLP endpoint are a loopback server this test owns, and `op`
//! is a stub this test writes. No real credential is used or written.
#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use serde_json::{Map, Value, json};
use t3_native_server::services::{
    Dispatch, ServiceContext,
    server_misc::{self, activity, attachments, signer},
};

const ALL_SCOPES: [&str; 10] = [
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "access:read",
    "access:write",
    "diagnostics:read",
    "environment:maintain",
    "filesystem:read",
    "filesystem:write",
];

// ── The harness ──────────────────────────────────────────────────────

fn context(state_dir: &Path, scopes: &[&str]) -> ServiceContext {
    ServiceContext {
        state_dir: state_dir.to_path_buf(),
        workspace_root: state_dir.parent().unwrap().to_path_buf(),
        granted_scopes: scopes.iter().map(|scope| scope.to_string()).collect(),
    }
}

/// A state directory named like the original's, inside a fresh temp dir.
fn state_dir() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("userdata");
    fs::create_dir_all(&state).unwrap();
    (root, state)
}

async fn call(ctx: &ServiceContext, tag: &str, payload: Value) -> Dispatch {
    server_misc::dispatch(ctx, tag, &payload)
        .await
        .expect("owned tag")
}

async fn ok(ctx: &ServiceContext, tag: &str, payload: Value) -> Value {
    match call(ctx, tag, payload).await {
        Dispatch::Success(value) => value,
        Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
        Dispatch::Stream { .. } => panic!("{tag} streamed"),
    }
}

async fn failure(ctx: &ServiceContext, tag: &str, payload: Value) -> Value {
    match call(ctx, tag, payload).await {
        Dispatch::Failure(error) => error,
        Dispatch::Success(value) => panic!("{tag} succeeded: {value}"),
        Dispatch::Stream { .. } => panic!("{tag} streamed"),
    }
}

/// Every owned tag with a payload that decodes, for the scope sweep.
fn owned_methods() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "server.getProcessResourceHistory",
            "diagnostics:read",
            json!({"windowMs": 60_000, "bucketMs": 15_000}),
        ),
        (
            "server.getResourceTelemetryHistory",
            "diagnostics:read",
            json!({"windowMs": 60_000, "bucketMs": 15_000}),
        ),
        (
            "server.retryResourceTelemetry",
            "environment:maintain",
            json!({}),
        ),
        ("subscribeResourceTelemetry", "diagnostics:read", json!({})),
        (
            "server.getUsageSummary",
            "diagnostics:read",
            json!({"sinceDay": "2026-01-01", "untilDay": "2026-01-02", "timeZone": "UTC"}),
        ),
        ("server.refreshUsageRates", "diagnostics:read", json!({})),
        ("server.getTraceDiagnostics", "diagnostics:read", json!({})),
        (
            "server.reclaimDatabaseSpace",
            "environment:maintain",
            json!({}),
        ),
        (
            "server.reportClientActivity",
            "orchestration:read",
            json!({
                "clientId": "scope-sweep", "clientKind": "web", "visible": true,
                "focused": true, "recentlyInteracted": false, "scopes": [],
                "observedAt": "2026-02-01T00:00:00.000Z",
            }),
        ),
        (
            "server.getNpmRelease",
            "orchestration:read",
            json!({"spec": "latest"}),
        ),
        (
            "server.checkOtlpEndpoint",
            "settings:write",
            json!({"signal": "traces", "url": "http://127.0.0.1:1/v1/traces"}),
        ),
        (
            "server.checkSecretSource",
            "settings:write",
            json!({"source": {"provider": "op", "reference": "op://Vault/Item/field"}}),
        ),
        ("tools.list", "orchestration:read", json!({})),
        (
            "attachments.createUploadUrl",
            "orchestration:operate",
            json!({"type": "image", "name": "shot.png", "mimeType": "image/png", "sizeBytes": 12}),
        ),
        (
            "attachments.delete",
            "orchestration:operate",
            json!({"attachmentId": "pending-00000000-0000-4000-8000-000000000000"}),
        ),
        (
            "assets.createUrl",
            "orchestration:read",
            json!({"resource": {"_tag": "attachment", "attachmentId": "pending-00000000-0000-4000-8000-000000000000"}}),
        ),
        (
            "assets.createUrl",
            "filesystem:read",
            json!({"resource": {"_tag": "workspace-file", "threadId": "thread-1", "path": "README.md"}}),
        ),
        (
            "assets.persistChatAttachments",
            "orchestration:operate",
            json!({"threadId": "thread-1", "messageId": "message-1", "attachments": []}),
        ),
        (
            "mcpApps.callTool",
            "orchestration:operate",
            json!({"threadId": "thread-1", "itemId": "item-1", "name": "run", "arguments": {}}),
        ),
        (
            "mcpApps.toolInfo",
            "orchestration:read",
            json!({"threadId": "thread-1", "itemId": "item-1", "name": "run"}),
        ),
        (
            "mcpApps.readResource",
            "orchestration:read",
            json!({"threadId": "thread-1", "itemId": "item-1", "uri": "ui://app/panel"}),
        ),
        (
            "mcpApps.updateModelContext",
            "orchestration:operate",
            json!({"threadId": "thread-1", "itemId": "item-1", "conversationThreadId": "thread-1"}),
        ),
        ("subscribeAuthAccess", "access:read", json!({})),
    ]
}

// ── The loopback server and the test hooks ───────────────────────────

/// The one loopback server every outside check in this file talks to, and the
/// one write of the test-hook variables, so no test rewrites another's
/// environment while it runs.
struct Hooks {
    base_url: String,
    /// Nothing listens here, so a connection is refused at once.
    closed_url: String,
    _scratch: tempfile::TempDir,
}

static HOOKS: LazyLock<Hooks> = LazyLock::new(|| {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let closed = TcpListener::bind("127.0.0.1:0").expect("bind closed");
    let closed_url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            std::thread::spawn(move || serve(stream));
        }
    });

    let scratch = tempfile::tempdir().expect("scratch dir");
    let npm = scratch.path().join("npm");
    write_executable(&npm, NPM_STUB);
    // SAFETY: the only write of these variables in this binary, made once
    // before any reader of them runs, behind the test-hook flag.
    unsafe {
        std::env::set_var("T3_NATIVE_SERVER_TEST_HOOKS", "1");
        std::env::set_var("T3_NATIVE_SERVER_TEST_NPM_REGISTRY_URL", &base_url);
        std::env::set_var(
            "T3_NATIVE_SERVER_TEST_RATES_URL",
            format!("{base_url}/rates"),
        );
        std::env::set_var("T3_NATIVE_SERVER_TEST_NPM_PATH", &npm);
        std::env::set_var("T3_NATIVE_SERVER_TEST_NPM_MISSING_SPEC", "4.4.4");
    }
    Hooks {
        base_url,
        closed_url,
        _scratch: scratch,
    }
});

/// `npm view --global --json t3@<spec> version t3code`, answered per spec.
const NPM_STUB: &str = r#"
spec=""
for argument in "$@"; do
  case "$argument" in t3@*) spec="${argument#t3@}";; esac
done
case "$spec" in
  1.2.3) echo '{"version":"1.2.3","t3code":{"databaseMigration":9}}';;
  2.2.2) echo '[{"version":"2.2.2"}]';;
  3.3.3) echo '"3.3.3"';;
  5.5.5) echo '{"error":{"code":"E404"}}'; exit 1;;
  6.6.6) echo '{"error":{"code":"EOTHER"}}'; exit 1;;
  7.7.7) echo 'not json';;
  *) echo '{"version":"0.0.0"}';;
esac
"#;

/// A rate table shaped like LiteLLM's, with two providers and no credential.
fn rate_table() -> Value {
    json!({
        "anthropic/claude-probe-1": {
            "input_cost_per_token": 0.000003,
            "output_cost_per_token": 0.000015,
            "cache_read_input_token_cost": 0.0000003,
        },
        "openai/gpt-probe-1": {
            "input_cost_per_token": 0.00000125,
            "output_cost_per_token": 0.00001,
        },
        "not-a-model": {"litellm_provider": "openai"},
    })
}

fn serve(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        let lowered = header.to_ascii_lowercase();
        if let Some(value) = lowered.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    if length > 0 {
        let mut body = vec![0u8; length];
        let _ = reader.read_exact(&mut body);
    }
    let path = request_line.split_whitespace().nth(1).unwrap_or("/");
    let (status, body) = match path {
        "/rates" => ("200 OK", rate_table().to_string()),
        "/rates-empty" => ("200 OK", "{}".to_owned()),
        "/otlp/accept" => ("200 OK", "{}".to_owned()),
        "/otlp/reject" => ("503 Service Unavailable", "busy".to_owned()),
        "/t3/3.1.4" => (
            "200 OK",
            json!({"version": "3.1.4", "t3code": {"databaseMigration": 7}}).to_string(),
        ),
        "/t3/4.4.4" => ("200 OK", json!({"version": "4.4.4"}).to_string()),
        "/t3/9.9.9" => ("404 Not Found", "{}".to_owned()),
        _ => ("404 Not Found", "{}".to_owned()),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn write_executable(path: &Path, source: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{source}")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

/// A rate cache the usage summary can load without any fetch.
fn write_rate_cache(state_dir: &Path) {
    let saved = json!({
        "fetchedAtMs": chrono_now_ms(),
        "document": rate_table(),
    });
    fs::write(
        state_dir.join("usage-model-rates.json"),
        serde_json::to_string(&saved).unwrap(),
    )
    .unwrap();
}

fn chrono_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

// ── Shapes, for the pinned fixture ───────────────────────────────────

/// A reply's shape: the same keys, and the same kind at every leaf, so a
/// pinned sample stays stable while clocks, ids, host paths and how many
/// processes this machine runs all move. An integral float is written without
/// its fraction, so no leaf is held to integer or float; a list is compared by
/// its first entry, since its length is no part of the shape.
fn same_shape(actual: &Value, pinned: &Value, at: &str) {
    match (actual, pinned) {
        (Value::Object(left), Value::Object(right)) => {
            let (mut left_keys, mut right_keys): (Vec<_>, Vec<_>) =
                (left.keys().collect(), right.keys().collect());
            left_keys.sort();
            right_keys.sort();
            assert_eq!(left_keys, right_keys, "keys at {at}");
            for (key, value) in left {
                same_shape(value, &right[key], &format!("{at}.{key}"));
            }
        }
        (Value::Array(left), Value::Array(right)) => {
            if let (Some(left), Some(right)) = (left.first(), right.first()) {
                same_shape(left, right, &format!("{at}[0]"));
            }
        }
        (Value::Number(_), Value::Number(_))
        | (Value::String(_), Value::String(_))
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Null, Value::Null) => {}
        _ => panic!("the kind differs at {at}: {actual} vs {pinned}"),
    }
}

// ── Routing and scopes ──────────────────────────────────────────────

#[tokio::test]
async fn unknown_tags_are_left_to_other_families() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    for tag in [
        "server.getSettings",
        "server.getHostResources",
        "server.updateProvider",
        "server.searchAcpRegistry",
    ] {
        assert!(
            server_misc::dispatch(&ctx, tag, &json!({})).await.is_none(),
            "{tag} is not this family's"
        );
    }
}

#[tokio::test]
async fn every_method_reports_its_first_missing_scope() {
    let (_root, state) = state_dir();
    for (tag, scope, payload) in owned_methods() {
        let granted: Vec<&str> = ALL_SCOPES
            .iter()
            .copied()
            .filter(|candidate| *candidate != scope)
            .collect();
        let denied = failure(&context(&state, &granted), tag, payload).await;
        assert_eq!(denied["_tag"], "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(denied["requiredPermission"], scope, "{tag}");
        assert_eq!(
            denied["message"],
            format!("The authenticated token is missing required scope: {scope}."),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn payloads_are_decoded_strictly() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let cases: Vec<(&str, Value)> = vec![
        ("server.getResourceTelemetryHistory", json!([])),
        (
            "server.getResourceTelemetryHistory",
            json!({"windowMs": -1, "bucketMs": 1_000}),
        ),
        ("server.retryResourceTelemetry", json!("now")),
        ("subscribeResourceTelemetry", json!("now")),
        (
            "server.getUsageSummary",
            json!({"sinceDay": "2026-1-1", "untilDay": "2026-01-02", "timeZone": "UTC"}),
        ),
        (
            "server.getUsageSummary",
            json!({"sinceDay": "2026-01-01", "untilDay": "2026-01-02", "timeZone": ""}),
        ),
        (
            "server.getUsageSummary",
            json!({"sinceDay": "2026-01-01", "untilDay": "2026-01-02", "timeZone": "UTC", "resolution": "minute"}),
        ),
        ("server.getTraceDiagnostics", json!(3)),
        ("server.reclaimDatabaseSpace", json!([1])),
        ("server.reportClientActivity", json!({"clientKind": "web"})),
        (
            "server.reportClientActivity",
            json!({"clientId": "c", "clientKind": "pager", "scopes": [], "observedAt": "2026-02-01T00:00:00.000Z"}),
        ),
        (
            "server.reportClientActivity",
            json!({
                "clientId": "c", "clientKind": "web", "visible": true, "focused": true,
                "recentlyInteracted": false, "scopes": [{"type": "weather"}],
                "observedAt": "2026-02-01T00:00:00.000Z",
            }),
        ),
        (
            "server.reportClientActivity",
            json!({
                "clientId": "c", "clientKind": "web", "visible": true, "focused": true,
                "recentlyInteracted": false, "scopes": [], "ttlMs": "soon",
                "observedAt": "2026-02-01T00:00:00.000Z",
            }),
        ),
        (
            "server.checkOtlpEndpoint",
            json!({"signal": "traces", "url": "ftp://example.invalid/v1"}),
        ),
        (
            "server.checkOtlpEndpoint",
            json!({"signal": "events", "url": "http://127.0.0.1:1/v1"}),
        ),
        (
            "server.checkSecretSource",
            json!({"source": {"provider": "op bad", "reference": "op://V/I/f"}}),
        ),
        (
            "server.checkSecretSource",
            json!({"source": {"provider": "op", "reference": "op://V/I/f\nsecond"}}),
        ),
        ("tools.list", json!({"projectId": ""})),
        (
            "attachments.createUploadUrl",
            json!({"type": "image", "name": "x.tiff", "mimeType": "image/tiff", "sizeBytes": 4}),
        ),
        (
            "attachments.createUploadUrl",
            json!({"type": "image", "name": "x.png", "mimeType": "image/png", "sizeBytes": 0}),
        ),
        (
            "attachments.createUploadUrl",
            json!({"type": "archive", "name": "x.zip", "mimeType": "application/zip", "sizeBytes": 4}),
        ),
        ("attachments.delete", json!({"attachmentId": "   "})),
        ("assets.createUrl", json!({"resource": {"_tag": "unknown"}})),
        (
            "assets.createUrl",
            json!({"resource": {"_tag": "attachment", "attachmentId": "id", "disposition": "download"}}),
        ),
        (
            "assets.persistChatAttachments",
            json!({"threadId": "t", "messageId": "m", "attachments": [{"type": "file", "name": "a", "mimeType": "image/png", "sizeBytes": 1, "dataUrl": "data:image/png;base64,AAAA"}]}),
        ),
        (
            "assets.persistChatAttachments",
            json!({"threadId": "t", "messageId": "m", "attachments": [{"type": "image", "name": "a", "mimeType": "text/plain", "sizeBytes": 1, "dataUrl": "data:text/plain;base64,AAAA"}]}),
        ),
        (
            "mcpApps.callTool",
            json!({"threadId": "t", "itemId": "item-1", "name": "run", "arguments": []}),
        ),
        (
            "mcpApps.toolInfo",
            json!({"threadId": "t", "itemId": "item-1"}),
        ),
        (
            "mcpApps.readResource",
            json!({"threadId": "t", "itemId": "item-1", "uri": ""}),
        ),
        (
            "mcpApps.updateModelContext",
            json!({"threadId": "t", "itemId": "item-1", "conversationThreadId": ""}),
        ),
        ("subscribeAuthAccess", json!("now")),
    ];
    for (tag, payload) in cases {
        let invalid = failure(&ctx, tag, payload.clone()).await;
        assert_eq!(
            invalid["_tag"], "RpcInvalidPayload",
            "{tag} accepted {payload}"
        );
        assert_eq!(invalid["method"], tag);
        assert_eq!(invalid["reason"], "InvalidPayload");
        assert!(
            invalid["message"].as_str().is_some_and(|m| !m.is_empty()),
            "{tag} said nothing about {payload}"
        );
    }
}

// ── Resource telemetry ──────────────────────────────────────────────

#[tokio::test]
async fn resource_telemetry_history_summarizes_the_sampled_window() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["diagnostics:read"]);
    let history = ok(
        &ctx,
        "server.getResourceTelemetryHistory",
        json!({"windowMs": 60_000, "bucketMs": 15_000}),
    )
    .await;
    assert_eq!(history["windowMs"], 60_000);
    assert_eq!(history["bucketMs"], 15_000);
    assert_eq!(history["sampleIntervalMs"], 0, "idle without a subscriber");
    assert!(history["readAt"].as_str().unwrap().ends_with('Z'));
    assert!(history["buckets"].is_array());
    assert_eq!(history["health"]["native"]["status"], "healthy");
    assert_eq!(history["health"]["desktop"]["status"], "unavailable");
    assert_eq!(history["health"]["native"]["lastError"]["_tag"], "None");
    let top = history["topProcesses"].as_array().unwrap();
    let server = top
        .iter()
        .find(|entry| entry["identity"]["pid"] == json!(std::process::id()))
        .expect("this process is its own server root");
    assert_eq!(server["category"], "server");
    assert_eq!(server["depth"], 0);

    // The window and the bucket are clamped, never rejected.
    let clamped = ok(
        &ctx,
        "server.getResourceTelemetryHistory",
        json!({"windowMs": 0, "bucketMs": 0}),
    )
    .await;
    assert_eq!(clamped["windowMs"], 1_000);
    assert_eq!(clamped["bucketMs"], 1_000);
    let capped = ok(
        &ctx,
        "server.getResourceTelemetryHistory",
        json!({"windowMs": 86_400_000, "bucketMs": 86_400_000}),
    )
    .await;
    assert_eq!(capped["windowMs"], 3_600_000);
    assert_eq!(capped["bucketMs"], 3_600_000);
}

#[tokio::test]
async fn process_resource_history_lists_the_server_tree() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["diagnostics:read"]);
    let history = ok(
        &ctx,
        "server.getProcessResourceHistory",
        json!({"windowMs": 30_000, "bucketMs": 5_000}),
    )
    .await;
    assert_eq!(history["windowMs"], 30_000);
    assert_eq!(history["bucketMs"], 5_000);
    assert_eq!(history["error"]["_tag"], "None");
    let processes = history["topProcesses"].as_array().unwrap();
    let server = processes
        .iter()
        .find(|entry| entry["pid"] == json!(std::process::id()))
        .expect("the server's own process");
    assert_eq!(server["isServerRoot"], true);
    assert_eq!(
        server["processKey"],
        format!("{}:{}", std::process::id(), server_start_time(&history))
    );
    assert!(server["command"].as_str().unwrap() != "unknown");
    assert!(server["cpuSecondsApprox"].as_f64().unwrap() >= 0.0);
    assert!(history["totalCpuSecondsApprox"].as_f64().unwrap() >= 0.0);
}

/// The start time the process key is built from, read back out of the reply.
fn server_start_time(history: &Value) -> i64 {
    let key = history["topProcesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["pid"] == json!(std::process::id()))
        .unwrap()["processKey"]
        .as_str()
        .unwrap()
        .to_owned();
    key.rsplit(':').next().unwrap().parse().unwrap()
}

#[tokio::test]
async fn retry_resource_telemetry_reports_the_source() {
    let (_root, state) = state_dir();
    let retried = ok(
        &context(&state, &["environment:maintain", "diagnostics:read"]),
        "server.retryResourceTelemetry",
        json!({}),
    )
    .await;
    assert_eq!(retried["accepted"], true);
    assert_eq!(retried["snapshot"]["health"]["native"]["status"], "healthy");
    assert!(retried["snapshot"]["processes"].is_array());
    assert_eq!(retried["snapshot"]["attribution"]["entries"], json!([]));
    assert_eq!(retried["snapshot"]["speedLimitPercent"]["_tag"], "None");
    assert_eq!(retried["snapshot"]["power"]["source"], "node-linux");
}

#[tokio::test]
async fn subscribe_resource_telemetry_streams_each_second() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["diagnostics:read"]);
    let (initial, mut updates) = match call(&ctx, "subscribeResourceTelemetry", json!({})).await {
        Dispatch::Stream { initial, updates } => (initial, updates),
        other => panic!("not a stream: {}", matches!(other, Dispatch::Success(_))),
    };
    assert_eq!(initial.len(), 1);
    assert!(initial[0]["readAt"].as_str().is_some());
    assert_eq!(initial[0]["sampleIntervalMs"], 1_000, "a subscriber is on");
    let next = tokio::time::timeout(Duration::from_secs(5), updates.recv())
        .await
        .expect("a sample within five seconds")
        .expect("the stream stays open");
    assert_eq!(next.len(), 1);
    assert!(next[0]["processes"].is_array());
    drop(updates);
}

// ── Trace diagnostics ───────────────────────────────────────────────

fn trace_line(name: &str, ended_at_ms: i64, duration_ms: f64, failed: bool) -> String {
    let mut record = json!({
        "name": name,
        "traceId": format!("trace-{name}"),
        "spanId": format!("span-{name}-{ended_at_ms}"),
        "durationMs": duration_ms,
        "startTimeUnixNano": ((ended_at_ms - duration_ms as i64) * 1_000_000).to_string(),
        "endTimeUnixNano": (ended_at_ms * 1_000_000).to_string(),
    });
    if failed {
        record["exit"] = json!({"_tag": "Failure", "cause": "  boom  "});
        record["events"] = json!([{
            "name": "span failed",
            "timeUnixNano": (ended_at_ms * 1_000_000).to_string(),
            "attributes": {"effect.logLevel": "ERROR"},
        }]);
    } else {
        record["events"] = json!([{
            "name": "span done",
            "timeUnixNano": (ended_at_ms * 1_000_000).to_string(),
            "attributes": {"effect.logLevel": "INFO"},
        }]);
    }
    record.to_string()
}

#[tokio::test]
async fn trace_diagnostics_aggregate_the_file_and_its_backups() {
    let (_root, state) = state_dir();
    let logs = state.join("logs");
    fs::create_dir_all(&logs).unwrap();
    let base = 1_780_000_000_000i64;
    let current = [
        trace_line("rpc.handle", base + 1_000, 1_500.0, false),
        trace_line("rpc.handle", base + 2_000, 400.0, true),
        trace_line("rpc.handle", base + 3_000, 400.0, true),
        trace_line("thread.compact", base + 4_000, 120.0, false),
        "not json".to_owned(),
        String::new(),
        // An interrupted stream is the client closing a subscription, which
        // the original leaves out of the slow spans.
        json!({
            "name": "rpc.stream",
            "traceId": "trace-stream",
            "spanId": "span-stream",
            "durationMs": 900_000.0,
            "startTimeUnixNano": (base * 1_000_000).to_string(),
            "endTimeUnixNano": ((base + 5_000) * 1_000_000).to_string(),
            "exit": {"_tag": "Interrupted"},
            "attributes": {"rpc.method": "subscribeResourceTelemetry"},
        })
        .to_string(),
    ]
    .join("\n");
    fs::write(logs.join("server.trace.ndjson"), current + "\n").unwrap();
    fs::write(
        logs.join("server.trace.ndjson.1"),
        trace_line("rpc.handle", base - 10_000, 50.0, false) + "\n",
    )
    .unwrap();

    let diagnostics = ok(
        &context(&state, &["diagnostics:read"]),
        "server.getTraceDiagnostics",
        json!({}),
    )
    .await;
    assert_eq!(
        diagnostics["traceFilePath"],
        logs.join("server.trace.ndjson").to_string_lossy().as_ref()
    );
    let scanned = diagnostics["scannedFilePaths"].as_array().unwrap();
    assert_eq!(scanned.len(), 11, "ten backups and the live file");
    assert!(
        scanned
            .last()
            .unwrap()
            .as_str()
            .unwrap()
            .ends_with("server.trace.ndjson")
    );
    assert!(
        scanned[0]
            .as_str()
            .unwrap()
            .ends_with("server.trace.ndjson.10"),
        "the oldest backup is read first"
    );
    assert_eq!(diagnostics["recordCount"], 6);
    assert_eq!(diagnostics["parseErrorCount"], 1);
    assert_eq!(diagnostics["failureCount"], 2);
    assert_eq!(diagnostics["interruptionCount"], 1);
    assert_eq!(diagnostics["slowSpanThresholdMs"], 1_000);
    assert_eq!(
        diagnostics["slowSpanCount"], 1,
        "the closed subscription is not a slow span"
    );
    assert_eq!(diagnostics["logLevelCounts"]["ERROR"], 2);
    assert_eq!(diagnostics["logLevelCounts"]["INFO"], 3);
    assert_eq!(diagnostics["topSpansByCount"][0]["name"], "rpc.handle");
    assert_eq!(diagnostics["topSpansByCount"][0]["count"], 4);
    assert_eq!(diagnostics["topSpansByCount"][0]["failureCount"], 2);
    assert_eq!(diagnostics["commonFailures"][0]["cause"], "boom");
    assert_eq!(diagnostics["commonFailures"][0]["count"], 2);
    assert_eq!(diagnostics["slowestSpans"][0]["name"], "rpc.handle");
    assert_eq!(diagnostics["slowestSpans"][0]["durationMs"], 1_500.0);
    assert_eq!(
        diagnostics["latestFailures"][0]["endedAt"], "2026-05-28T20:26:43.000Z",
        "the newest failure first"
    );
    assert_eq!(
        diagnostics["latestWarningAndErrorLogs"][0]["level"],
        "ERROR"
    );
    assert_eq!(diagnostics["partialFailure"]["_tag"], "None");
    assert_eq!(diagnostics["error"]["_tag"], "None");
}

#[tokio::test]
async fn trace_diagnostics_report_a_missing_file() {
    let (_root, state) = state_dir();
    let diagnostics = ok(
        &context(&state, &["diagnostics:read"]),
        "server.getTraceDiagnostics",
        json!({}),
    )
    .await;
    assert_eq!(diagnostics["recordCount"], 0);
    assert_eq!(diagnostics["error"]["_tag"], "Some");
    assert_eq!(
        diagnostics["error"]["value"]["kind"],
        "trace-file-not-found"
    );
    assert_eq!(
        diagnostics["error"]["value"]["message"],
        "No local trace files were found."
    );
    assert_eq!(diagnostics["partialFailure"]["_tag"], "None");
}

// ── The npm release check ───────────────────────────────────────────

#[tokio::test]
async fn npm_release_comes_from_npm_and_falls_back_to_the_registry() {
    LazyLock::force(&HOOKS);
    let (_root, state) = state_dir();
    let ctx = context(&state, &["orchestration:read"]);

    let release = ok(&ctx, "server.getNpmRelease", json!({"spec": "1.2.3"})).await;
    assert_eq!(release, json!({"version": "1.2.3", "databaseMigration": 9}));
    assert_eq!(
        ok(&ctx, "server.getNpmRelease", json!({"spec": "2.2.2"})).await,
        json!({"version": "2.2.2"}),
        "npm's one-element array"
    );
    assert_eq!(
        ok(&ctx, "server.getNpmRelease", json!({"spec": "3.3.3"})).await,
        json!({"version": "3.3.3"}),
        "npm's bare version string"
    );
    assert_eq!(
        ok(&ctx, "server.getNpmRelease", json!({"spec": "5.5.5"})).await,
        Value::Null,
        "E404 is no release, not a failure"
    );
    for (spec, reason) in [
        ("6.6.6", "npm could not read release metadata."),
        ("7.7.7", "npm returned invalid release metadata."),
        ("8.8.8", "npm returned invalid release metadata."),
    ] {
        let error = failure(&ctx, "server.getNpmRelease", json!({"spec": spec})).await;
        assert_eq!(error["_tag"], "ServerNpmReleaseError", "{spec}");
        assert_eq!(error["reason"], reason, "{spec}");
    }
    let invalid = failure(&ctx, "server.getNpmRelease", json!({"spec": "v1"})).await;
    assert_eq!(invalid["reason"], "Invalid release version or track.");

    // `4.4.4` is the one spec the hook reports npm as missing for, so the
    // public-registry fallback answers it.
    assert_eq!(
        ok(&ctx, "server.getNpmRelease", json!({"spec": "4.4.4"})).await,
        json!({"version": "4.4.4"})
    );
}

// ── The OTLP endpoint check ─────────────────────────────────────────

#[tokio::test]
async fn otlp_check_reports_accepted_rejected_and_unreachable() {
    LazyLock::force(&HOOKS);
    let (_root, state) = state_dir();
    let ctx = context(&state, &["settings:write"]);
    let accepted = ok(
        &ctx,
        "server.checkOtlpEndpoint",
        json!({"signal": "traces", "url": format!("{}/otlp/accept", HOOKS.base_url)}),
    )
    .await;
    assert_eq!(accepted["_tag"], "Accepted");
    assert!(accepted["latencyMs"].as_i64().unwrap() >= 0);

    let rejected = ok(
        &ctx,
        "server.checkOtlpEndpoint",
        json!({"signal": "metrics", "url": format!("{}/otlp/reject", HOOKS.base_url)}),
    )
    .await;
    assert_eq!(rejected["_tag"], "Rejected");
    assert_eq!(rejected["status"], 503);

    let unreachable = ok(
        &ctx,
        "server.checkOtlpEndpoint",
        json!({"signal": "logs", "url": format!("{}/v1/logs", HOOKS.closed_url)}),
    )
    .await;
    assert_eq!(unreachable["_tag"], "Unreachable");
    assert_eq!(unreachable["timedOut"], false);
}

// ── Usage ───────────────────────────────────────────────────────────

#[tokio::test]
async fn usage_rates_are_parsed_and_cached_on_disk() {
    LazyLock::force(&HOOKS);
    let (_root, state) = state_dir();
    let pricing = ok(
        &context(&state, &["diagnostics:read"]),
        "server.refreshUsageRates",
        json!({}),
    )
    .await;
    assert!(
        ["fresh", "cached"].contains(&pricing["status"].as_str().unwrap()),
        "{pricing}"
    );
    assert!(
        pricing["knownModels"].as_i64().unwrap() >= 2,
        "two models and their aliases: {pricing}"
    );
    assert!(
        pricing["source"]
            .as_str()
            .unwrap()
            .starts_with("https://raw.githubusercontent.com/"),
        "the reply names the original's source, never a test URL"
    );
    if pricing["status"] == "fresh" {
        let saved: Value = serde_json::from_str(
            &fs::read_to_string(state.join("usage-model-rates.json")).unwrap(),
        )
        .unwrap();
        assert!(saved["fetchedAtMs"].as_i64().unwrap() > 0);
        assert!(saved["document"]["anthropic/claude-probe-1"].is_object());
    }
}

#[tokio::test]
async fn usage_summary_rejects_a_window_it_cannot_read() {
    LazyLock::force(&HOOKS);
    let (_root, state) = state_dir();
    write_rate_cache(&state);
    let ctx = context(&state, &["diagnostics:read"]);
    let backwards = failure(
        &ctx,
        "server.getUsageSummary",
        json!({"sinceDay": "2026-02-02", "untilDay": "2026-02-01", "timeZone": "UTC"}),
    )
    .await;
    assert_eq!(backwards["_tag"], "UsageReadError");
    assert_eq!(backwards["reason"], "invalidWindow");
    assert_eq!(
        backwards["detail"],
        "sinceDay '2026-02-02' is after untilDay '2026-02-01'"
    );

    let no_instants = failure(
        &ctx,
        "server.getUsageSummary",
        json!({"sinceDay": "2026-02-01", "untilDay": "2026-02-01", "timeZone": "UTC", "resolution": "hour"}),
    )
    .await;
    assert_eq!(
        no_instants["detail"],
        "Hourly usage requires valid sinceTime and untilTime instants"
    );

    let too_wide = failure(
        &ctx,
        "server.getUsageSummary",
        json!({
            "sinceDay": "2026-02-01", "untilDay": "2026-02-03", "timeZone": "UTC",
            "resolution": "hour",
            "sinceTime": "2026-02-01T00:00:00.000Z",
            "untilTime": "2026-02-03T00:00:00.000Z",
        }),
    )
    .await;
    assert_eq!(
        too_wide["detail"],
        "Hourly usage window must be greater than zero and at most 24 hours"
    );
}

#[tokio::test]
async fn usage_summary_reads_an_empty_window_with_its_pricing() {
    LazyLock::force(&HOOKS);
    let (_root, state) = state_dir();
    write_rate_cache(&state);
    let summary = ok(
        &context(&state, &["diagnostics:read"]),
        "server.getUsageSummary",
        json!({
            "sinceDay": "2026-02-01", "untilDay": "2026-02-02", "timeZone": "Europe/Berlin",
            "modelFilter": ["claude-probe-1"],
        }),
    )
    .await;
    assert_eq!(summary["contractVersion"], 6);
    assert_eq!(summary["timeZone"], "Europe/Berlin");
    assert_eq!(summary["sinceDay"], "2026-02-01");
    assert_eq!(summary["untilDay"], "2026-02-02");
    assert_eq!(summary["buckets"], json!([]));
    assert_eq!(summary["sources"], json!([]));
    assert_eq!(summary["accessRequests"], json!([]));
    assert_eq!(summary["modelFilter"], json!(["claude-probe-1"]));
    assert!(summary["scanDurationMs"].as_i64().unwrap() >= 0);
    assert!(
        ["fresh", "cached"].contains(&summary["pricing"]["status"].as_str().unwrap()),
        "the saved table is loaded without a fetch: {}",
        summary["pricing"]
    );
}

// ── The secret-source check ─────────────────────────────────────────

fn write_secret_provider(state_dir: &Path) {
    let settings = json!({
        "secretProviders": {
            "op": {
                "kind": "one_password",
                "label": "1Password (work)",
                "config": {"account": "work.1password.com"},
            },
            "vaultless": {"kind": "one_password", "label": "No account"},
        }
    });
    fs::write(
        state_dir.join("settings.json"),
        serde_json::to_string(&settings).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn secret_source_check_resolves_only_a_readable_reference() {
    let (root, state) = state_dir();
    write_secret_provider(&state);
    // A stub `op` on PATH; no real vault, account or secret is involved.
    let bin = root.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    write_executable(
        &bin.join("op"),
        r#"
for argument in "$@"; do
  case "$argument" in
    op://Vault/Readable/field) printf 'a-value';  exit 0;;
    op://Vault/Blank/field)    printf '';         exit 0;;
    op://Vault/Missing/field)  exit 1;;
  esac
done
exit 1
"#,
    );
    let path = format!(
        "{}:{}",
        bin.to_string_lossy(),
        std::env::var("PATH").unwrap_or_default()
    );
    let ctx = context(&state, &["settings:write", "providers:manage"]);

    // The stub is reached through PATH, which this child alone is given.
    let resolved = run_secret_check(&ctx, &path, "op", "op://Vault/Readable/field").await;
    assert_eq!(resolved["_tag"], "Resolved");
    for reference in ["op://Vault/Blank/field", "op://Vault/Missing/field"] {
        let failed = run_secret_check(&ctx, &path, "op", reference).await;
        assert_eq!(failed["_tag"], "Failed", "{reference}");
        assert_eq!(
            failed["detail"],
            "Could not read this secret from \"1Password (work)\". Check the provider's settings and that its store is unlocked."
        );
    }
    let unknown = run_secret_check(&ctx, &path, "nowhere", "op://Vault/Readable/field").await;
    assert_eq!(unknown["_tag"], "Failed");
    assert_eq!(
        unknown["detail"],
        "Could not read this secret from \"nowhere\". Check the provider's settings and that its store is unlocked."
    );
    let no_account = run_secret_check(&ctx, &path, "vaultless", "op://Vault/Readable/field").await;
    assert_eq!(no_account["_tag"], "Failed");
    assert_eq!(
        no_account["detail"],
        "Could not read this secret from \"No account\". Check the provider's settings and that its store is unlocked."
    );
    let not_a_reference = run_secret_check(&ctx, &path, "op", "/etc/passwd").await;
    assert_eq!(not_a_reference["_tag"], "Failed");
}

/// `op` is found on PATH, which belongs to the whole process, so each check
/// runs in a child of this test that alone is given the stub's directory.
async fn run_secret_check(
    ctx: &ServiceContext,
    path: &str,
    provider: &str,
    reference: &str,
) -> Value {
    let payload = json!({"source": {"provider": provider, "reference": reference}});
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("secret_check_child")
        .arg("--nocapture")
        .arg("--ignored")
        .env("PATH", path)
        .env("T3_SERVER_MISC_CHILD_STATE_DIR", &ctx.state_dir)
        .env("T3_SERVER_MISC_CHILD_PAYLOAD", payload.to_string())
        .output()
        .await
        .expect("run the child check");
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .find_map(|line| line.strip_prefix("SECRET-CHECK "))
        .unwrap_or_else(|| panic!("the child printed no reply: {text}"));
    serde_json::from_str(line).expect("the child's reply parses")
}

/// Run by `run_secret_check` only, with the stub `op` on its own PATH.
#[tokio::test]
#[ignore = "a child of secret_source_check_resolves_only_a_readable_reference"]
async fn secret_check_child() {
    let state = PathBuf::from(std::env::var("T3_SERVER_MISC_CHILD_STATE_DIR").unwrap());
    let payload: Value =
        serde_json::from_str(&std::env::var("T3_SERVER_MISC_CHILD_PAYLOAD").unwrap()).unwrap();
    let ctx = context(&state, &["settings:write", "providers:manage"]);
    let reply = ok(&ctx, "server.checkSecretSource", payload).await;
    println!("SECRET-CHECK {reply}");
}

// ── The agent tool list ─────────────────────────────────────────────

#[tokio::test]
async fn tools_list_merges_the_project_over_the_environment() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["orchestration:read"]);
    let empty = ok(&ctx, "tools.list", json!({})).await;
    assert_eq!(empty, json!({"mcpServers": [], "skills": []}));

    fs::write(
        state.join("settings.json"),
        serde_json::to_string(&json!({
            "mcpServers": {
                "docs": {"enabled": true, "transport": {"type": "http", "url": "https://docs.invalid/mcp"}},
                "shell": {"enabled": true, "transport": {"type": "stdio", "command": "mcp-shell", "args": ["--safe"]}},
                "broken": {"enabled": true},
            },
            "projectSettingsOverrides": {
                "project-1": {
                    "mcpServers": {
                        "docs": {"enabled": false},
                        "extra": {"enabled": true, "transport": {"type": "stdio", "command": "mcp-extra"}},
                    }
                }
            },
        }))
        .unwrap(),
    )
    .unwrap();

    let environment = ok(&ctx, "tools.list", json!({})).await;
    let names: Vec<&str> = environment["mcpServers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|server| server["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["docs", "shell"],
        "an entry with no transport is out"
    );
    assert_eq!(
        environment["mcpServers"][0]["summary"],
        "https://docs.invalid/mcp"
    );
    assert_eq!(environment["mcpServers"][0]["definedBy"], "settings");
    assert_eq!(environment["mcpServers"][1]["summary"], "mcp-shell --safe");
    assert_eq!(environment["skills"], json!([]));

    let project = ok(&ctx, "tools.list", json!({"projectId": "project-1"})).await;
    let servers = project["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 3);
    assert_eq!(servers[0]["name"], "docs");
    assert_eq!(servers[0]["enabled"], false, "the project switched it off");
    assert_eq!(
        servers[0]["summary"], "https://docs.invalid/mcp",
        "inherited"
    );
    assert_eq!(servers[0]["definedBy"], "settings");
    assert_eq!(servers[1]["name"], "extra");
    assert_eq!(servers[1]["definedBy"], "project");
    assert_eq!(servers[1]["summary"], "mcp-extra");

    fs::write(state.join("settings.json"), "{not json").unwrap();
    let error = failure(&ctx, "tools.list", json!({})).await;
    assert_eq!(error["_tag"], "ServerSettingsError");
    assert_eq!(
        error["settingsPath"],
        state.join("settings.json").to_string_lossy().as_ref()
    );
}

// ── Attachments ─────────────────────────────────────────────────────

#[tokio::test]
async fn upload_urls_are_signed_and_point_at_the_upload_route() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["orchestration:operate"]);
    let issued = ok(
        &ctx,
        "attachments.createUploadUrl",
        json!({"type": "image", "name": "shot.png", "mimeType": "image/png", "sizeBytes": 2_048}),
    )
    .await;
    let attachment_id = issued["attachmentId"].as_str().unwrap().to_owned();
    assert!(attachment_id.starts_with("pending-"), "{attachment_id}");
    assert_eq!(
        attachments::parse_thread_segment(&attachment_id).as_deref(),
        Some("pending")
    );
    let relative_url = issued["relativeUrl"].as_str().unwrap();
    let rest = relative_url
        .strip_prefix("/api/attachments/upload/")
        .expect("the upload route");
    let (encoded, signature) = rest.rsplit_once('.').expect("payload and signature");
    assert!(
        signer::verify(&state, encoded, signature).unwrap(),
        "the minted URL verifies with this state directory's key"
    );
    assert!(
        !signer::verify(&state, "other-claims", signature).unwrap(),
        "the signature is over these claims alone"
    );
    let claims: Value =
        serde_json::from_slice(&signer::base64_url_decode(encoded).unwrap()).unwrap();
    assert_eq!(
        claims,
        json!({
            "version": 1,
            "kind": "attachment-upload",
            "type": "image",
            "attachmentId": attachment_id,
            "name": "shot.png",
            "mimeType": "image/png",
            "sizeBytes": 2_048,
            "expiresAt": issued["expiresAt"],
        })
    );
    let ttl = issued["expiresAt"].as_i64().unwrap() - chrono_now_ms();
    assert!((0..=600_000).contains(&ttl), "ten minutes at most: {ttl}");

    // The signing key is this state directory's, kept to the owner alone.
    let key = state.join("secrets").join("asset-access-signing-key.bin");
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::metadata(&key).unwrap().len(), 32);

    // A file upload keeps its extension in the id, and an SVG is named one.
    let file = ok(
        &ctx,
        "attachments.createUploadUrl",
        json!({"type": "file", "name": "notes", "mimeType": "image/svg+xml", "sizeBytes": 10}),
    )
    .await;
    let file_claims: Value = serde_json::from_slice(
        &signer::base64_url_decode(
            file["relativeUrl"]
                .as_str()
                .unwrap()
                .strip_prefix("/api/attachments/upload/")
                .unwrap()
                .rsplit_once('.')
                .unwrap()
                .0,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(file_claims["name"], "notes.svg");
    assert_eq!(
        attachments::parse_file_extension(file["attachmentId"].as_str().unwrap()).as_deref(),
        Some("svg")
    );
}

#[tokio::test]
async fn deleting_an_attachment_touches_only_a_pending_upload() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["orchestration:operate"]);
    let dir = attachments::attachments_dir(&state);
    fs::create_dir_all(&dir).unwrap();
    let pending = "pending-11111111-1111-4111-8111-111111111111";
    let stored = "thread-2-22222222-2222-4222-8222-222222222222";
    fs::write(dir.join(format!("{pending}.png")), b"pending").unwrap();
    fs::write(dir.join(format!("{stored}.png")), b"stored").unwrap();

    assert_eq!(
        ok(&ctx, "attachments.delete", json!({"attachmentId": pending})).await,
        Value::Null
    );
    assert!(!dir.join(format!("{pending}.png")).exists());

    assert_eq!(
        ok(&ctx, "attachments.delete", json!({"attachmentId": stored})).await,
        Value::Null,
        "a stored attachment answers the same"
    );
    assert!(
        dir.join(format!("{stored}.png")).exists(),
        "but is not deleted"
    );

    // A traversal is not a pending id and reaches nothing.
    fs::write(state.join("settings.json"), "{}").unwrap();
    for escape in ["pending-../settings", "../settings", "pending-x/y"] {
        let _ = ok(&ctx, "attachments.delete", json!({"attachmentId": escape})).await;
    }
    assert!(state.join("settings.json").exists());
}

#[tokio::test]
async fn stale_pending_uploads_are_swept() {
    let (_root, state) = state_dir();
    let dir = attachments::attachments_dir(&state);
    fs::create_dir_all(&dir).unwrap();
    let old = dir.join("pending-33333333-3333-4333-8333-333333333333.png");
    let fresh = dir.join("pending-44444444-4444-4444-8444-444444444444.png");
    let stored = dir.join("thread-5-55555555-5555-4555-8555-555555555555.png");
    for path in [&old, &fresh, &stored] {
        fs::write(path, b"bytes").unwrap();
    }
    attachments::set_modified(&old, Duration::from_secs(48 * 3_600));
    attachments::set_modified(&stored, Duration::from_secs(72 * 3_600));

    let swept = attachments::sweep_stale_pending(&dir, chrono_now_ms());
    assert_eq!(swept, 1, "only the day-old pending upload");
    assert!(!old.exists());
    assert!(fresh.exists());
    assert!(stored.exists(), "a stored attachment is never swept");
}

#[tokio::test]
async fn persisting_chat_attachments_writes_the_decoded_image() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["orchestration:operate"]);
    // A one-pixel GIF, as a client sends one.
    let gif = "R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";
    let bytes = 34i64;
    let persisted = ok(
        &ctx,
        "assets.persistChatAttachments",
        json!({
            "threadId": "thread-7",
            "messageId": "message-7",
            "attachments": [{
                "type": "image",
                "name": "pixel.gif",
                "mimeType": "image/gif",
                "sizeBytes": bytes,
                "dataUrl": format!("data:image/gif;base64,{gif}"),
            }],
        }),
    )
    .await;
    let attachment = &persisted["attachments"][0];
    assert_eq!(attachment["type"], "image");
    assert_eq!(attachment["name"], "pixel.gif");
    assert_eq!(attachment["mimeType"], "image/gif");
    assert_eq!(attachment["sizeBytes"], bytes);
    let id = attachment["id"].as_str().unwrap();
    assert!(id.starts_with("thread-7-"), "{id}");
    let written = attachments::attachments_dir(&state).join(format!("{id}.gif"));
    assert_eq!(fs::metadata(&written).unwrap().len(), bytes as u64);

    // The same bytes in the same message keep the same identifier.
    let again = ok(
        &ctx,
        "assets.persistChatAttachments",
        json!({
            "threadId": "thread-7",
            "messageId": "message-7",
            "attachments": [{
                "type": "image", "name": "pixel.gif", "mimeType": "image/gif",
                "sizeBytes": bytes, "dataUrl": format!("data:image/gif;base64,{gif}"),
            }],
        }),
    )
    .await;
    assert_eq!(again["attachments"][0]["id"], attachment["id"]);

    for (data_url, size, message) in [
        (
            format!("data:image/gif;base64,{gif}"),
            bytes + 1,
            "Attachment pixel.gif size does not match its payload.",
        ),
        (
            "data:image/gif;base64,****".to_owned(),
            4,
            "Attachment pixel.gif has an invalid image payload.",
        ),
        (
            "data:image/png;base64,AAAA".to_owned(),
            3,
            "Attachment pixel.gif has an invalid image payload.",
        ),
    ] {
        let error = failure(
            &ctx,
            "assets.persistChatAttachments",
            json!({
                "threadId": "thread-7",
                "messageId": "message-7",
                "attachments": [{
                    "type": "image", "name": "pixel.gif", "mimeType": "image/gif",
                    "sizeBytes": size, "dataUrl": data_url,
                }],
            }),
        )
        .await;
        assert_eq!(error["_tag"], "PersistChatAttachmentsError");
        assert_eq!(error["message"], message);
    }
}

// ── Asset URLs ──────────────────────────────────────────────────────

#[tokio::test]
async fn asset_urls_are_minted_for_a_stored_attachment() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let dir = attachments::attachments_dir(&state);
    fs::create_dir_all(&dir).unwrap();
    let attachment_id = "thread-9-66666666-6666-4666-8666-666666666666";
    // A 2×1 PNG, so the reply can carry its dimensions.
    let png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72,
        0xB6, 0x0D, 0x24, 0x00, 0x00, 0x00, 0x10, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x60,
        0x18, 0x05, 0xA3, 0x60, 0x14, 0x8C, 0x02, 0x08, 0x00, 0x00, 0x04, 0x10, 0x00, 0x01, 0x5C,
        0xCD, 0xFF, 0x69, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44,
    ];
    fs::write(dir.join(format!("{attachment_id}.png")), png).unwrap();

    let minted = ok(
        &ctx,
        "assets.createUrl",
        json!({"resource": {"_tag": "attachment", "attachmentId": attachment_id}}),
    )
    .await;
    let url = minted["relativeUrl"].as_str().expect("a relative URL");
    let rest = url.strip_prefix("/api/assets/").expect("the asset route");
    let (claims_and_signature, file_name) = rest.rsplit_once('/').expect("the file name last");
    assert_eq!(file_name, format!("{attachment_id}.png"));
    let (encoded, signature) = claims_and_signature
        .rsplit_once('.')
        .expect("payload and signature");
    assert!(signer::verify(&state, encoded, signature).unwrap());
    let claims: Value =
        serde_json::from_slice(&signer::base64_url_decode(encoded).unwrap()).unwrap();
    assert_eq!(
        claims,
        json!({
            "version": 1,
            "kind": "attachment",
            "attachmentId": attachment_id,
            "expiresAt": minted["expiresAt"],
        })
    );
    assert_eq!(minted["imageDimensions"], json!({"width": 2, "height": 1}));

    let missing = failure(
        &ctx,
        "assets.createUrl",
        json!({"resource": {"_tag": "attachment", "attachmentId": "pending-77777777-7777-4777-8777-777777777777"}}),
    )
    .await;
    assert_eq!(missing["_tag"], "AssetAttachmentNotFoundError");

    for (resource, tag) in [
        (
            json!({"_tag": "workspace-file", "threadId": "thread-9", "path": "README.md"}),
            "AssetWorkspaceContextNotFoundError",
        ),
        (
            json!({"_tag": "draft-workspace-file", "cwd": "/tmp", "path": "README.md"}),
            "AssetWorkspaceContextNotFoundError",
        ),
        (
            json!({"_tag": "tool-output-image", "threadId": "thread-9", "itemId": "item-1", "index": 0}),
            "AssetWorkspaceAssetNotFoundError",
        ),
        (
            json!({"_tag": "project-favicon", "cwd": "/tmp/work"}),
            "AssetProjectFaviconNotFoundError",
        ),
    ] {
        let refused = failure(&ctx, "assets.createUrl", json!({"resource": resource})).await;
        assert_eq!(refused["_tag"], tag, "{}", refused);
    }
}

// ── Client activity, MCP apps, maintenance and access ───────────────

#[tokio::test]
async fn reporting_client_activity_takes_a_lease() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["orchestration:read"]);
    assert_eq!(
        ok(
            &ctx,
            "server.reportClientActivity",
            json!({
                "clientId": "lease-test-client",
                "clientKind": "web",
                "visible": true,
                "focused": true,
                "recentlyInteracted": true,
                "observedAt": "2026-02-01T00:00:00.000Z",
                "ttlMs": 45_000,
                "scopes": [
                    {"type": "server-config"},
                    {"type": "provider-status", "instanceId": "anthropic-1"},
                    {"type": "vcs-status", "cwd": "/tmp/work"},
                    {"type": "thread", "threadId": "thread-3"},
                ],
            }),
        )
        .await,
        Value::Null
    );
    assert!(activity::scope_is_leased("server-config"));
    assert!(activity::scope_is_leased("provider-status:anthropic-1"));
    assert!(activity::scope_is_leased("vcs-status:/tmp/work"));
    assert!(activity::scope_is_leased("thread:thread-3"));
    assert!(!activity::scope_is_leased("thread:never-reported"));

    // A TTL above the ceiling is clamped, not refused.
    assert_eq!(
        ok(
            &ctx,
            "server.reportClientActivity",
            json!({
                "clientId": "lease-test-client",
                "clientKind": "desktop-renderer",
                "visible": false,
                "focused": false,
                "recentlyInteracted": false,
                "observedAt": "2026-02-01T00:00:00.000Z",
                "ttlMs": 10_000_000,
                "scopes": [{"type": "diagnostics"}],
            }),
        )
        .await,
        Value::Null
    );
    assert!(activity::scope_is_leased("diagnostics"));
}

#[tokio::test]
async fn mcp_app_requests_report_a_thread_that_is_not_an_app() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    for (tag, payload) in [
        (
            "mcpApps.callTool",
            json!({"threadId": "thread-4", "itemId": "item-4", "name": "run", "arguments": {"x": 1}}),
        ),
        (
            "mcpApps.toolInfo",
            json!({"threadId": "thread-4", "itemId": "item-4", "name": "run"}),
        ),
        (
            "mcpApps.readResource",
            json!({"threadId": "thread-4", "itemId": "item-4", "uri": "ui://app/panel"}),
        ),
        (
            "mcpApps.updateModelContext",
            json!({"threadId": "thread-4", "itemId": "item-4", "conversationThreadId": "thread-4", "content": [{"type": "text"}]}),
        ),
    ] {
        let refused = failure(&ctx, tag, payload).await;
        assert_eq!(refused["_tag"], "McpAppRequestError", "{tag}");
        assert_eq!(refused["threadId"], "thread-4", "{tag}");
        assert_eq!(refused["reason"], "not-an-app", "{tag}");
    }
}

#[tokio::test]
async fn reclaiming_database_space_names_the_command_to_run() {
    let (root, state) = state_dir();
    let refused = failure(
        &context(&state, &["environment:maintain"]),
        "server.reclaimDatabaseSpace",
        json!({}),
    )
    .await;
    assert_eq!(refused["_tag"], "DatabaseReclaimError");
    assert_eq!(
        refused["reason"],
        format!(
            "Stop T3 Code on this machine, then run: t3 doctor --base-dir {}",
            root.path().to_string_lossy()
        )
    );
}

#[tokio::test]
async fn subscribing_to_access_reports_no_store() {
    let (_root, state) = state_dir();
    let refused = failure(
        &context(&state, &["access:read"]),
        "subscribeAuthAccess",
        json!({}),
    )
    .await;
    assert_eq!(refused["_tag"], "AuthAccessStreamError");
    assert_eq!(
        refused["message"],
        "This server does not keep an access store."
    );
}

// ── The pinned wire samples ─────────────────────────────────────────

/// One sample per family of replies, for the node check against the original
/// schemas. Built in one test so the samples are made in a known order.
async fn wire_samples() -> Value {
    LazyLock::force(&HOOKS);
    let (root, state) = state_dir();
    write_rate_cache(&state);
    let ctx = context(&state, &ALL_SCOPES);
    let mut samples: Map<String, Value> = Map::new();
    let mut add = |name: &str, method: &str, kind: &str, reply: &Value| {
        samples.insert(
            name.to_owned(),
            json!({"method": method, "kind": kind, "reply": reply}),
        );
    };

    // Telemetry.
    let telemetry_history = ok(
        &ctx,
        "server.getResourceTelemetryHistory",
        json!({"windowMs": 60_000, "bucketMs": 15_000}),
    )
    .await;
    add(
        "resourceTelemetryHistory",
        "server.getResourceTelemetryHistory",
        "success",
        &telemetry_history,
    );
    let process_history = ok(
        &ctx,
        "server.getProcessResourceHistory",
        json!({"windowMs": 60_000, "bucketMs": 15_000}),
    )
    .await;
    add(
        "processResourceHistory",
        "server.getProcessResourceHistory",
        "success",
        &process_history,
    );
    let retried = ok(&ctx, "server.retryResourceTelemetry", json!({})).await;
    add(
        "retryResourceTelemetry",
        "server.retryResourceTelemetry",
        "success",
        &retried,
    );
    let (initial, updates) = match call(&ctx, "subscribeResourceTelemetry", json!({})).await {
        Dispatch::Stream { initial, updates } => (initial, updates),
        _ => panic!("subscribeResourceTelemetry did not stream"),
    };
    add(
        "resourceTelemetrySnapshot",
        "subscribeResourceTelemetry",
        "success",
        &initial[0],
    );
    drop(updates);

    // Usage.
    let summary = ok(
        &ctx,
        "server.getUsageSummary",
        json!({"sinceDay": "2026-02-01", "untilDay": "2026-02-02", "timeZone": "UTC"}),
    )
    .await;
    add(
        "usageSummary",
        "server.getUsageSummary",
        "success",
        &summary,
    );
    let usage_error = failure(
        &ctx,
        "server.getUsageSummary",
        json!({"sinceDay": "2026-02-02", "untilDay": "2026-02-01", "timeZone": "UTC"}),
    )
    .await;
    add(
        "usageReadError",
        "server.getUsageSummary",
        "error",
        &usage_error,
    );
    let pricing = ok(&ctx, "server.refreshUsageRates", json!({})).await;
    add(
        "usagePricing",
        "server.refreshUsageRates",
        "success",
        &pricing,
    );

    // Trace diagnostics, over a written file and a missing one.
    let logs = state.join("logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(
        logs.join("server.trace.ndjson"),
        [
            trace_line("rpc.handle", 1_780_000_001_000, 1_500.0, false),
            trace_line("rpc.handle", 1_780_000_002_000, 20.0, true),
        ]
        .join("\n")
            + "\n",
    )
    .unwrap();
    let diagnostics = ok(&ctx, "server.getTraceDiagnostics", json!({})).await;
    add(
        "traceDiagnostics",
        "server.getTraceDiagnostics",
        "success",
        &diagnostics,
    );

    // The outside checks.
    let release = ok(&ctx, "server.getNpmRelease", json!({"spec": "1.2.3"})).await;
    add("npmRelease", "server.getNpmRelease", "success", &release);
    let npm_error = failure(&ctx, "server.getNpmRelease", json!({"spec": "6.6.6"})).await;
    add(
        "npmReleaseError",
        "server.getNpmRelease",
        "error",
        &npm_error,
    );
    let accepted = ok(
        &ctx,
        "server.checkOtlpEndpoint",
        json!({"signal": "traces", "url": format!("{}/otlp/accept", HOOKS.base_url)}),
    )
    .await;
    add(
        "otlpAccepted",
        "server.checkOtlpEndpoint",
        "success",
        &accepted,
    );
    let rejected = ok(
        &ctx,
        "server.checkOtlpEndpoint",
        json!({"signal": "traces", "url": format!("{}/otlp/reject", HOOKS.base_url)}),
    )
    .await;
    add(
        "otlpRejected",
        "server.checkOtlpEndpoint",
        "success",
        &rejected,
    );
    let unreachable = ok(
        &ctx,
        "server.checkOtlpEndpoint",
        json!({"signal": "traces", "url": format!("{}/v1/traces", HOOKS.closed_url)}),
    )
    .await;
    add(
        "otlpUnreachable",
        "server.checkOtlpEndpoint",
        "success",
        &unreachable,
    );
    // No provider named `probe` is configured, so the check fails without a
    // vault, an account or a label of the user's reaching the samples.
    let secret = ok(
        &ctx,
        "server.checkSecretSource",
        json!({"source": {"provider": "probe", "reference": "op://Vault/Item/field"}}),
    )
    .await;
    add(
        "secretSourceCheck",
        "server.checkSecretSource",
        "success",
        &secret,
    );

    // The tool list, over two servers written for this sample alone.
    fs::write(
        state.join("settings.json"),
        serde_json::to_string(&json!({
            "mcpServers": {
                "docs": {"enabled": true, "transport": {"type": "http", "url": "https://docs.invalid/mcp"}},
                "shell": {"enabled": false, "transport": {"type": "stdio", "command": "mcp-shell", "args": ["--safe"]}},
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let tools = ok(&ctx, "tools.list", json!({})).await;
    add("toolsList", "tools.list", "success", &tools);

    // Attachments and assets.
    let issued = ok(
        &ctx,
        "attachments.createUploadUrl",
        json!({"type": "image", "name": "shot.png", "mimeType": "image/png", "sizeBytes": 2_048}),
    )
    .await;
    add(
        "attachmentUploadUrl",
        "attachments.createUploadUrl",
        "success",
        &issued,
    );
    let persisted = ok(
        &ctx,
        "assets.persistChatAttachments",
        json!({
            "threadId": "thread-7",
            "messageId": "message-7",
            "attachments": [{
                "type": "image", "name": "pixel.gif", "mimeType": "image/gif", "sizeBytes": 34,
                "dataUrl": "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==",
            }],
        }),
    )
    .await;
    add(
        "persistedChatAttachments",
        "assets.persistChatAttachments",
        "success",
        &persisted,
    );
    let attachment_id = persisted["attachments"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let asset_url = ok(
        &ctx,
        "assets.createUrl",
        json!({"resource": {"_tag": "attachment", "attachmentId": attachment_id}}),
    )
    .await;
    add("assetUrl", "assets.createUrl", "success", &asset_url);
    let asset_error = failure(
        &ctx,
        "assets.createUrl",
        json!({"resource": {"_tag": "workspace-file", "threadId": "thread-9", "path": "README.md"}}),
    )
    .await;
    add("assetUrlError", "assets.createUrl", "error", &asset_error);

    // The two methods that answer with nothing.
    let reported = ok(
        &ctx,
        "server.reportClientActivity",
        json!({
            "clientId": "wire-sample-client", "clientKind": "web", "visible": true,
            "focused": true, "recentlyInteracted": false,
            "observedAt": "2026-02-01T00:00:00.000Z",
            "scopes": [{"type": "server-config"}],
        }),
    )
    .await;
    add(
        "clientActivityReported",
        "server.reportClientActivity",
        "success",
        &reported,
    );
    let deleted = ok(
        &ctx,
        "attachments.delete",
        json!({"attachmentId": "pending-00000000-0000-4000-8000-000000000000"}),
    )
    .await;
    add(
        "attachmentDeleted",
        "attachments.delete",
        "success",
        &deleted,
    );

    // The typed refusals and the authorization error.
    let mcp_error = failure(
        &ctx,
        "mcpApps.toolInfo",
        json!({"threadId": "thread-4", "itemId": "item-4", "name": "run"}),
    )
    .await;
    add(
        "mcpAppRequestError",
        "mcpApps.toolInfo",
        "error",
        &mcp_error,
    );
    for (name, tag, payload) in [
        (
            "mcpAppCallToolError",
            "mcpApps.callTool",
            json!({"threadId": "thread-4", "itemId": "item-4", "name": "run", "arguments": {}}),
        ),
        (
            "mcpAppReadResourceError",
            "mcpApps.readResource",
            json!({"threadId": "thread-4", "itemId": "item-4", "uri": "ui://app/panel"}),
        ),
        (
            "mcpAppUpdateModelContextError",
            "mcpApps.updateModelContext",
            json!({"threadId": "thread-4", "itemId": "item-4", "conversationThreadId": "thread-4"}),
        ),
    ] {
        let refused = failure(&ctx, tag, payload).await;
        add(name, tag, "error", &refused);
    }
    let reclaim = failure(&ctx, "server.reclaimDatabaseSpace", json!({})).await;
    add(
        "databaseReclaimError",
        "server.reclaimDatabaseSpace",
        "error",
        &reclaim,
    );
    let access = failure(&ctx, "subscribeAuthAccess", json!({})).await;
    add(
        "authAccessStreamError",
        "subscribeAuthAccess",
        "error",
        &access,
    );
    let denied = failure(&context(&state, &[]), "tools.list", json!({})).await;
    add(
        "environmentAuthorizationError",
        "tools.list",
        "error",
        &denied,
    );
    let settings_error = {
        fs::write(state.join("settings.json"), "{not json").unwrap();
        failure(&ctx, "tools.list", json!({})).await
    };
    add(
        "serverSettingsError",
        "tools.list",
        "error",
        &settings_error,
    );
    let invalid = failure(&ctx, "server.checkOtlpEndpoint", json!({})).await;
    add(
        "rpcInvalidPayload",
        "server.checkOtlpEndpoint",
        "error",
        &invalid,
    );

    drop(root);
    Value::Object(samples)
}

#[tokio::test]
async fn replies_match_the_pinned_wire_samples() {
    let live = wire_samples().await;
    if let Some(out) = std::env::var_os("SERVER_MISC_WIRE_OUT") {
        fs::write(out, serde_json::to_string_pretty(&live).unwrap() + "\n").unwrap();
    }
    let pinned: Value = serde_json::from_str(include_str!("../fixtures/server_misc-wire.json"))
        .expect("the pinned samples parse");
    let pinned = pinned.as_object().expect("an object of samples");
    let live = live.as_object().expect("an object of samples");
    assert_eq!(
        pinned.keys().collect::<Vec<_>>(),
        live.keys().collect::<Vec<_>>(),
        "the pinned file covers every live sample"
    );
    let mut methods: BTreeMap<&str, usize> = BTreeMap::new();
    for (name, sample) in pinned {
        assert_eq!(sample["method"], live[name]["method"], "{name}");
        assert_eq!(sample["kind"], live[name]["kind"], "{name}");
        same_shape(&live[name]["reply"], &sample["reply"], name);
        *methods
            .entry(sample["method"].as_str().unwrap())
            .or_default() += 1;
    }
    assert!(
        methods.len() >= 15,
        "the samples cover the families: {methods:?}"
    );
    let text = serde_json::to_string(&pinned).unwrap();
    for secret in ["sk-", "op://Vault/Item", "1Password"] {
        assert!(
            !text.contains(secret),
            "the pinned samples carry no secret or label: {secret}"
        );
    }
}
