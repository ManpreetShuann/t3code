//! What a client observes from the `misc_ops` family, in temp directories only.
//!
//! Nothing here reaches the network and nothing real is updated: the agent
//! transcripts are synthetic files under a temp `HOME`, the relay client is a
//! stub executable this test writes, and the update methods never run a
//! command on this server, which has no managed service to update. No real
//! credential is used or written.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, misc_ops};

const ALL_SCOPES: [&str; 8] = [
    "orchestration:read",
    "orchestration:operate",
    "access:write",
    "relay:read",
    "relay:write",
    "providers:manage",
    "environment:maintain",
    "settings:write",
];

/// `HOME`, `PATH` and the cloudflared override are process-wide, so only one
/// test at a time may hold them.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static REAL_HOME: LazyLock<Option<String>> = LazyLock::new(|| std::env::var("HOME").ok());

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
    misc_ops::dispatch(ctx, tag, &payload)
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

fn tag_of(value: &Value) -> &str {
    value
        .get("_tag")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// Every owned tag with a payload that decodes, for the scope sweep.
fn owned_methods() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        ("agentSessions.scan", "orchestration:read", json!({})),
        (
            "agentSessions.import",
            "orchestration:operate",
            json!({"projectId": "project-1"}),
        ),
        (
            "guestShare.create",
            "access:write",
            json!({"threadId": "thread-1"}),
        ),
        ("cloud.getRelayClientStatus", "relay:read", json!({})),
        ("cloud.installRelayClient", "relay:write", json!({})),
        (
            "secrets.answerRequest",
            "orchestration:operate",
            json!({
                "threadId": "thread-1", "turnItemId": "item-1",
                "answer": {"type": "decline"},
            }),
        ),
        (
            "agentFeedback.answerRequest",
            "orchestration:operate",
            json!({"threadId": "thread-1", "turnItemId": "item-1", "answer": "decline"}),
        ),
        (
            "threadHandoff.options",
            "orchestration:read",
            json!({"threadId": "thread-1"}),
        ),
        (
            "threadHandoff.start",
            "orchestration:operate",
            json!({"threadId": "thread-1", "environmentId": "env-1"}),
        ),
        (
            "threadHandoff.adopt",
            "orchestration:operate",
            json!({"threadId": "thread-1"}),
        ),
        (
            "threadHandoff.cancel",
            "orchestration:operate",
            json!({"threadId": "thread-1"}),
        ),
        (
            "server.updateServer",
            "environment:maintain",
            json!({"targetVersion": "9.9.9"}),
        ),
        (
            "server.updateServerWithProgress",
            "environment:maintain",
            json!({"targetVersion": "9.9.9"}),
        ),
        (
            "server.commitDesktopUpdate",
            "environment:maintain",
            json!({"requestId": "request-1"}),
        ),
        (
            "server.listTextGeneratorModels",
            "settings:write",
            json!({"id": "openai"}),
        ),
        (
            "server.prepareTriage",
            "orchestration:operate",
            json!({"client": {}}),
        ),
    ]
}

// ── Scopes ───────────────────────────────────────────────────────────

#[tokio::test]
async fn every_method_reports_its_missing_scope() {
    let (_root, state) = state_dir();
    for (tag, required, payload) in owned_methods() {
        let granted: Vec<&str> = ALL_SCOPES
            .iter()
            .copied()
            .filter(|scope| *scope != required)
            .collect();
        let ctx = context(&state, &granted);
        let error = failure(&ctx, tag, payload).await;
        assert_eq!(tag_of(&error), "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(
            error.get("requiredPermission").and_then(Value::as_str),
            Some(required),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn a_reference_answer_also_needs_providers_manage() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["orchestration:operate"]);
    let payload = json!({
        "threadId": "thread-1",
        "turnItemId": "item-1",
        "answer": {
            "type": "reference",
            "reference": {"provider": "op", "reference": "op://Vault/Item/field"},
        },
    });
    let error = failure(&ctx, "secrets.answerRequest", payload).await;
    assert_eq!(
        error.get("requiredPermission").and_then(Value::as_str),
        Some("providers:manage")
    );
    // The same method without a reference answer needs only the base scope.
    let error = failure(
        &ctx,
        "secrets.answerRequest",
        json!({
            "threadId": "thread-1", "turnItemId": "item-1",
            "answer": {"type": "decline"},
        }),
    )
    .await;
    assert_eq!(tag_of(&error), "SecretRequestError");
}

#[tokio::test]
async fn a_secret_reference_in_the_payload_needs_providers_manage() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &["settings:write"]);
    let payload = json!({
        "id": "openai",
        "config": {
            "kind": "openaiCompatible",
            "baseUrl": "https://example.invalid/v1",
            "apiKey": {"provider": "op", "reference": "op://Vault/Item/field"},
        },
    });
    let error = failure(&ctx, "server.listTextGeneratorModels", payload).await;
    assert_eq!(
        error.get("requiredPermission").and_then(Value::as_str),
        Some("providers:manage")
    );
}

// ── Payload decoding ─────────────────────────────────────────────────

#[tokio::test]
async fn a_payload_the_original_rejects_is_rejected_here() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let cases: Vec<(&str, Value)> = vec![
        ("agentSessions.import", json!({})),
        ("agentSessions.import", json!({"projectId": ""})),
        (
            "agentSessions.import",
            json!({"projectId": "p", "expectedWorkspaceRoot": " /padded "}),
        ),
        ("guestShare.create", json!({"threadId": 7})),
        (
            "secrets.answerRequest",
            json!({"threadId": "t", "turnItemId": "i", "answer": {"type": "shout"}}),
        ),
        (
            "agentFeedback.answerRequest",
            json!({"threadId": "t", "turnItemId": "i", "answer": "maybe"}),
        ),
        ("threadHandoff.start", json!({"threadId": "t"})),
        (
            "server.updateServer",
            json!({"targetVersion": "9.9.9", "channel": "stable"}),
        ),
        ("server.commitDesktopUpdate", json!({})),
        (
            "server.listTextGeneratorModels",
            json!({"id": "not a slug"}),
        ),
        (
            "server.listTextGeneratorModels",
            json!({"id": "openai", "config": {"kind": "openaiCompatible", "baseUrl": "ftp://example.invalid"}}),
        ),
        (
            "server.prepareTriage",
            json!({"client": {"deviceType": "toaster"}}),
        ),
    ];
    for (tag, payload) in cases {
        let error = failure(&ctx, tag, payload.clone()).await;
        assert_eq!(tag_of(&error), "RpcInvalidPayload", "{tag} {payload}");
        assert_eq!(error.get("method").and_then(Value::as_str), Some(tag));
    }
}

#[tokio::test]
async fn an_empty_input_tolerates_excess_properties() {
    // `Schema.Struct({})` ignores what it does not name, as Effect's decoder does.
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let result = ok(&ctx, "agentSessions.scan", json!({"extra": true})).await;
    assert!(result.get("scannedAt").is_some());
}

// ── The transcript scan ──────────────────────────────────────────────

struct Fixture {
    _state_root: tempfile::TempDir,
    _home_root: tempfile::TempDir,
    _work_root: tempfile::TempDir,
    state: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    plain: PathBuf,
}

/// A temp `HOME` holding one Claude, one Codex and one Pi transcript, and a
/// work directory with a git checkout and a plain folder for them to name.
fn fixture() -> Fixture {
    let (state_root, state) = state_dir();
    let home_root = tempfile::tempdir().unwrap();
    let home = home_root.path().join("person");
    let work_root = tempfile::tempdir().unwrap();
    let repo = work_root.path().join("widgets");
    let plain = work_root.path().join("notes");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&plain).unwrap();
    write(
        &repo.join(".git").join("config"),
        "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@github.com:acme/widgets.git\n",
    );

    // Pi is disabled by default, so the scan sees it only when settings enable it.
    write(
        &state.join("settings.json"),
        &json!({"providerInstances": {"pi": {"driver": "pi", "enabled": true}}}).to_string(),
    );

    write(
        &home
            .join(".claude")
            .join("projects")
            .join("-widgets")
            .join("aaaa.jsonl"),
        &format!(
            "{}\n{}\n",
            json!({"type": "user", "cwd": repo.to_string_lossy(), "message": {"role": "user"}}),
            json!({"type": "assistant", "cwd": repo.to_string_lossy()}),
        ),
    );
    let codex_day = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("01")
        .join("02");
    write(
        &codex_day.join("rollout-2026-01-02T03-04-05-11111111-2222-3333-4444-555555555555.jsonl"),
        &format!(
            "{}\n",
            json!({
                "type": "session_meta",
                "payload": {"cwd": plain.to_string_lossy(), "source": {"cli": {}}},
            }),
        ),
    );
    // A subagent's rollout is excluded, whatever cwd its later records hold.
    write(
        &codex_day.join("rollout-2026-01-02T03-04-06-99999999-8888-7777-6666-555555555555.jsonl"),
        &format!(
            "{}\n{}\n",
            json!({
                "type": "session_meta",
                "payload": {"source": {"subagent": {"parent": "x"}}},
            }),
            json!({"type": "user", "cwd": repo.to_string_lossy()}),
        ),
    );
    write(
        &home
            .join(".pi")
            .join("agent")
            .join("sessions")
            .join("widgets")
            .join("one.jsonl"),
        &format!(
            "{}\n",
            json!({"type": "session", "cwd": repo.to_string_lossy()}),
        ),
    );

    Fixture {
        _state_root: state_root,
        _home_root: home_root,
        _work_root: work_root,
        state,
        home,
        repo,
        plain,
    }
}

/// Points the process at a temp home for the duration of one test.
fn with_home(home: &Path) {
    // SAFETY: the caller holds GATE, so no other test of this binary reads or
    // writes the environment meanwhile.
    unsafe {
        std::env::set_var("HOME", home);
        std::env::remove_var("CLAUDE_CONFIG_DIR");
        std::env::remove_var("CODEX_HOME");
        std::env::remove_var("PI_CODING_AGENT_DIR");
        std::env::remove_var("PI_CODING_AGENT_SESSION_DIR");
    }
}

fn restore_home() {
    // SAFETY: as above.
    unsafe {
        match REAL_HOME.as_deref() {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
    }
}

fn candidate<'a>(result: &'a Value, path: &Path) -> &'a Value {
    result
        .get("candidates")
        .and_then(Value::as_array)
        .expect("candidates")
        .iter()
        .find(|candidate| {
            candidate.get("path").and_then(Value::as_str) == Some(&path.to_string_lossy())
        })
        .unwrap_or_else(|| panic!("no candidate for {}: {result}", path.display()))
}

#[tokio::test]
async fn the_scan_groups_local_transcripts_by_their_working_directory() {
    let _guard = GATE.lock().await;
    let fixture = fixture();
    with_home(&fixture.home);
    let ctx = context(&fixture.state, &ALL_SCOPES);
    let result = ok(&ctx, "agentSessions.scan", json!({})).await;
    restore_home();

    let repo = candidate(&result, &fixture.repo);
    assert_eq!(repo.get("title").and_then(Value::as_str), Some("widgets"));
    assert_eq!(
        repo.get("sources").and_then(Value::as_array),
        Some(&vec![json!("claudeAgent"), json!("pi")])
    );
    // Two Claude records are one transcript; Pi adds another.
    assert_eq!(repo.get("threadCount").and_then(Value::as_u64), Some(2));
    assert_eq!(repo.get("alreadyImported"), Some(&json!(false)));
    assert_eq!(repo.get("projectId"), None);
    assert_eq!(
        repo.get("git"),
        Some(&json!({"remoteKey": "github.com/acme/widgets", "repository": "acme/widgets"}))
    );
    assert!(
        repo.get("lastActiveAt")
            .and_then(Value::as_str)
            .is_some_and(|at| at.ends_with('Z')),
        "{repo}"
    );

    let plain = candidate(&result, &fixture.plain);
    assert_eq!(
        plain.get("sources").and_then(Value::as_array),
        Some(&vec![json!("codex")])
    );
    assert_eq!(plain.get("threadCount").and_then(Value::as_u64), Some(1));
    // A folder with no repository has no git identity.
    assert_eq!(plain.get("git"), Some(&Value::Null));

    // The subagent rollout named the repository but is not counted.
    let candidates = result.get("candidates").and_then(Value::as_array).unwrap();
    assert_eq!(candidates.len(), 2, "{result}");
    assert!(result.get("scannedAt").and_then(Value::as_str).is_some());
}

#[tokio::test]
async fn a_scanned_directory_that_is_already_a_project_carries_its_id() {
    let _guard = GATE.lock().await;
    let fixture = fixture();
    write(
        &fixture.state.join("workspace").join("projects.json"),
        &json!({
            "projects": [{
                "projectId": "project-widgets",
                "title": "Widgets",
                "workspaceRoot": fixture.repo.to_string_lossy(),
                "deletedAt": null,
            }],
        })
        .to_string(),
    );
    with_home(&fixture.home);
    let ctx = context(&fixture.state, &ALL_SCOPES);
    let result = ok(&ctx, "agentSessions.scan", json!({})).await;
    restore_home();

    let repo = candidate(&result, &fixture.repo);
    assert_eq!(repo.get("alreadyImported"), Some(&json!(true)));
    assert_eq!(
        repo.get("projectId").and_then(Value::as_str),
        Some("project-widgets")
    );
    let plain = candidate(&result, &fixture.plain);
    assert_eq!(plain.get("alreadyImported"), Some(&json!(false)));
}

#[tokio::test]
async fn a_linked_worktree_counts_toward_its_main_checkout() {
    let _guard = GATE.lock().await;
    let fixture = fixture();
    let main = fixture.repo.clone();
    let worktree = fixture
        .repo
        .parent()
        .unwrap()
        .join("widgets-feature")
        .to_path_buf();
    fs::create_dir_all(&worktree).unwrap();
    // `.git` file -> `<main>/.git/worktrees/feature`, whose commondir names the
    // main checkout's own `.git`.
    let git_dir = main.join(".git").join("worktrees").join("feature");
    fs::create_dir_all(&git_dir).unwrap();
    write(&git_dir.join("commondir"), "../..\n");
    write(
        &worktree.join(".git"),
        &format!("gitdir: {}\n", git_dir.to_string_lossy()),
    );
    // One Pi session in the worktree, which belongs to the main checkout.
    write(
        &fixture
            .home
            .join(".pi")
            .join("agent")
            .join("sessions")
            .join("feature")
            .join("two.jsonl"),
        &format!(
            "{}\n",
            json!({"type": "session", "cwd": worktree.to_string_lossy()}),
        ),
    );

    with_home(&fixture.home);
    let ctx = context(&fixture.state, &ALL_SCOPES);
    let result = ok(&ctx, "agentSessions.scan", json!({})).await;
    restore_home();

    let repo = candidate(&result, &main);
    // Claude's one transcript, Pi's two.
    assert_eq!(repo.get("threadCount").and_then(Value::as_u64), Some(3));
    let candidates = result.get("candidates").and_then(Value::as_array).unwrap();
    assert!(
        !candidates
            .iter()
            .any(|one| one.get("path").and_then(Value::as_str)
                == Some(&worktree.to_string_lossy())),
        "the worktree is not offered on its own: {result}"
    );
}

#[tokio::test]
async fn a_disabled_instance_is_not_scanned() {
    let _guard = GATE.lock().await;
    let fixture = fixture();
    // Pi disabled again, so only its sessions disappear.
    write(
        &fixture.state.join("settings.json"),
        &json!({"providerInstances": {"pi": {"driver": "pi", "enabled": false}}}).to_string(),
    );
    with_home(&fixture.home);
    let ctx = context(&fixture.state, &ALL_SCOPES);
    let result = ok(&ctx, "agentSessions.scan", json!({})).await;
    restore_home();

    let repo = candidate(&result, &fixture.repo);
    assert_eq!(
        repo.get("sources").and_then(Value::as_array),
        Some(&vec![json!("claudeAgent")])
    );
    assert_eq!(repo.get("threadCount").and_then(Value::as_u64), Some(1));
}

#[tokio::test]
async fn an_instance_home_from_its_environment_is_scanned() {
    let _guard = GATE.lock().await;
    let fixture = fixture();
    let elsewhere = fixture.home.join("claude-work");
    write(
        &elsewhere.join("projects").join("-notes").join("bbbb.jsonl"),
        &format!(
            "{}\n",
            json!({"type": "user", "cwd": fixture.plain.to_string_lossy()}),
        ),
    );
    write(
        &fixture.state.join("settings.json"),
        &json!({
            "providerInstances": {
                "claude-work": {
                    "driver": "claudeAgent",
                    "environment": [{"name": "CLAUDE_CONFIG_DIR", "value": elsewhere.to_string_lossy()}],
                },
            },
        })
        .to_string(),
    );
    with_home(&fixture.home);
    let ctx = context(&fixture.state, &ALL_SCOPES);
    let result = ok(&ctx, "agentSessions.scan", json!({})).await;
    restore_home();

    // The default instance still reads `~/.claude`, and the named one its own home.
    let repo = candidate(&result, &fixture.repo);
    assert_eq!(repo.get("threadCount").and_then(Value::as_u64), Some(1));
    let plain = candidate(&result, &fixture.plain);
    assert_eq!(
        plain.get("sources").and_then(Value::as_array),
        Some(&vec![json!("claudeAgent"), json!("codex")])
    );
}

#[tokio::test]
async fn unreadable_settings_fail_the_scan_as_read_settings() {
    let _guard = GATE.lock().await;
    let fixture = fixture();
    // A directory where the settings file belongs cannot be read at all.
    fs::remove_file(fixture.state.join("settings.json")).unwrap();
    fs::create_dir_all(fixture.state.join("settings.json")).unwrap();
    with_home(&fixture.home);
    let ctx = context(&fixture.state, &ALL_SCOPES);
    let error = failure(&ctx, "agentSessions.scan", json!({})).await;
    restore_home();

    assert_eq!(tag_of(&error), "AgentSessionScanError");
    assert_eq!(
        error.get("operation").and_then(Value::as_str),
        Some("read-settings")
    );
}

// ── The import ───────────────────────────────────────────────────────

#[tokio::test]
async fn the_import_refuses_a_project_that_does_not_exist() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let error = failure(
        &ctx,
        "agentSessions.import",
        json!({"projectId": "missing"}),
    )
    .await;
    assert_eq!(tag_of(&error), "AgentSessionImportProjectNotFoundError");
    assert_eq!(
        error.get("projectId").and_then(Value::as_str),
        Some("missing")
    );
}

#[tokio::test]
async fn the_import_refuses_a_project_whose_directory_changed() {
    let (_root, state) = state_dir();
    write(
        &state.join("workspace").join("projects.json"),
        &json!({
            "projects": [{"projectId": "project-1", "workspaceRoot": "/work/widgets"}],
        })
        .to_string(),
    );
    let ctx = context(&state, &ALL_SCOPES);
    let error = failure(
        &ctx,
        "agentSessions.import",
        json!({"projectId": "project-1", "expectedWorkspaceRoot": "/work/other"}),
    )
    .await;
    assert_eq!(tag_of(&error), "AgentSessionImportProjectChangedError");

    // The same root, spelled with a trailing separator, is the same directory.
    let error = failure(
        &ctx,
        "agentSessions.import",
        json!({"projectId": "project-1", "expectedWorkspaceRoot": "/work/widgets/"}),
    )
    .await;
    assert_eq!(tag_of(&error), "AgentSessionScanError");
    assert_eq!(
        error.get("operation").and_then(Value::as_str),
        Some("read-projects")
    );
}

// ── The relay client ─────────────────────────────────────────────────

/// A `cloudflared` that answers `version` and nothing else.
fn cloudflared_stub(directory: &Path, version: &str) -> PathBuf {
    let path = directory.join("cloudflared");
    write(
        &path,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = version ]; then echo 'cloudflared version {version} (built 2026-10-01)'; exit 0; fi\nexit 1\n"
        ),
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn with_override(path: Option<&Path>) {
    // SAFETY: the caller holds GATE.
    unsafe {
        match path {
            Some(path) => std::env::set_var("T3CODE_CLOUDFLARED_PATH", path),
            None => std::env::remove_var("T3CODE_CLOUDFLARED_PATH"),
        }
    }
}

#[tokio::test]
async fn the_relay_status_reads_the_overridden_executable() {
    let _guard = GATE.lock().await;
    let (root, state) = state_dir();
    let stub = cloudflared_stub(root.path(), "2026.10.4");
    with_override(Some(&stub));
    let ctx = context(&state, &ALL_SCOPES);
    let status = ok(&ctx, "cloud.getRelayClientStatus", json!({})).await;
    with_override(None);

    assert_eq!(
        status,
        json!({
            "status": "available",
            "executablePath": stub.to_string_lossy(),
            "source": "override",
            "version": "2026.10.4",
        })
    );
}

#[tokio::test]
async fn the_relay_status_refuses_an_executable_below_the_minimum() {
    let _guard = GATE.lock().await;
    let (root, state) = state_dir();
    let stub = cloudflared_stub(root.path(), "2026.9.9");
    with_override(Some(&stub));
    let ctx = context(&state, &ALL_SCOPES);
    let status = ok(&ctx, "cloud.getRelayClientStatus", json!({})).await;
    // The install never downloads here: an override that cannot serve is an error.
    let error = failure(&ctx, "cloud.installRelayClient", json!({})).await;
    with_override(None);

    assert_eq!(
        status.get("status").and_then(Value::as_str),
        Some("missing")
    );
    assert_eq!(tag_of(&error), "RelayClientInstallFailedError");
    assert_eq!(
        error.get("reason").and_then(Value::as_str),
        Some("override_missing")
    );
}

#[tokio::test]
async fn the_managed_relay_client_is_used_when_it_is_installed() {
    let _guard = GATE.lock().await;
    let (root, state) = state_dir();
    with_override(None);
    // `<baseDir>/tools/cloudflared/<version>/<platform>-<arch>/cloudflared`.
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let managed = root
        .path()
        .join("tools")
        .join("cloudflared")
        .join("2026.10.4")
        .join(format!("{platform}-{arch}"));
    fs::create_dir_all(&managed).unwrap();
    let stub = cloudflared_stub(&managed, "2026.10.4");

    let ctx = context(&state, &ALL_SCOPES);
    let status = ok(&ctx, "cloud.getRelayClientStatus", json!({})).await;
    assert_eq!(
        status.get("source").and_then(Value::as_str),
        Some("managed"),
        "{status}"
    );
    assert_eq!(
        status.get("executablePath").and_then(Value::as_str),
        Some(stub.to_string_lossy().as_ref())
    );

    // An install with it in place reports the stages and keeps it.
    match call(&ctx, "cloud.installRelayClient", json!({})).await {
        Dispatch::Stream { initial, .. } => {
            let stages: Vec<&str> = initial
                .iter()
                .filter_map(|event| event.get("stage").and_then(Value::as_str))
                .collect();
            assert_eq!(stages.first(), Some(&"checking"), "{initial:?}");
            let last = initial.last().expect("a final event");
            assert_eq!(last.get("type").and_then(Value::as_str), Some("complete"));
            assert_eq!(
                last.pointer("/status/status").and_then(Value::as_str),
                Some("available"),
                "{last}"
            );
        }
        other => panic!(
            "expected a stream, got {}",
            match other {
                Dispatch::Success(value) => value.to_string(),
                Dispatch::Failure(error) => error.to_string(),
                Dispatch::Stream { .. } => unreachable!(),
            }
        ),
    }
}

// ── The refusals this server's own shape produces ────────────────────

#[tokio::test]
async fn a_guest_link_is_refused_by_the_reason_settings_give() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let error = failure(&ctx, "guestShare.create", json!({"threadId": "thread-1"})).await;
    assert_eq!(
        error,
        json!({"_tag": "GuestShareCreateError", "reason": "disabled"})
    );

    write(
        &state.join("settings.json"),
        &json!({"guestSharingEnabled": true}).to_string(),
    );
    let error = failure(&ctx, "guestShare.create", json!({"threadId": "thread-1"})).await;
    assert_eq!(
        error,
        json!({"_tag": "GuestShareCreateError", "reason": "connect_unavailable"})
    );
}

#[tokio::test]
async fn thread_answers_and_handoffs_report_no_such_thread() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let error = failure(
        &ctx,
        "secrets.answerRequest",
        json!({
            "threadId": "thread-1", "turnItemId": "item-1",
            "answer": {"type": "save", "secret": "not-a-real-secret"},
        }),
    )
    .await;
    assert_eq!(
        error,
        json!({"_tag": "SecretRequestError", "reason": "not_found"})
    );

    let error = failure(
        &ctx,
        "agentFeedback.answerRequest",
        json!({"threadId": "thread-1", "turnItemId": "item-1", "answer": "send"}),
    )
    .await;
    assert_eq!(
        error,
        json!({"_tag": "AgentFeedbackRequestError", "reason": "not_found"})
    );

    for tag in [
        "threadHandoff.options",
        "threadHandoff.adopt",
        "threadHandoff.cancel",
    ] {
        let error = failure(&ctx, tag, json!({"threadId": "thread-1"})).await;
        assert_eq!(tag_of(&error), "ThreadHandoffError", "{tag}");
        assert_eq!(
            error.get("reason").and_then(Value::as_str),
            Some("not_found")
        );
        assert_eq!(
            error.get("message").and_then(Value::as_str),
            Some("The thread was not found.")
        );
    }
}

#[tokio::test]
async fn the_self_update_reports_that_this_server_is_not_managed() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    for tag in ["server.updateServer", "server.updateServerWithProgress"] {
        let error = failure(
            &ctx,
            tag,
            json!({"targetVersion": "9.9.9", "channel": "latest", "stageOnly": false}),
        )
        .await;
        assert_eq!(tag_of(&error), "ServerSelfUpdateError", "{tag}");
        assert_eq!(
            error.get("reason").and_then(Value::as_str),
            Some(
                "Remote updates require the T3 Code background service. Run `t3 service install` on the server machine."
            )
        );
    }
    let error = failure(
        &ctx,
        "server.commitDesktopUpdate",
        json!({"requestId": "request-1"}),
    )
    .await;
    assert_eq!(
        error.get("reason").and_then(Value::as_str),
        Some("This server cannot commit a desktop app update.")
    );
}

#[tokio::test]
async fn the_model_list_reports_a_generator_that_is_gone() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let error = failure(
        &ctx,
        "server.listTextGeneratorModels",
        json!({"id": "openai"}),
    )
    .await;
    assert_eq!(tag_of(&error), "TextGeneratorError");
    assert_eq!(
        error.get("detail").and_then(Value::as_str),
        Some("That text generator no longer exists.")
    );
}

#[tokio::test]
async fn the_model_list_reports_a_secret_it_cannot_resolve() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let error = failure(
        &ctx,
        "server.listTextGeneratorModels",
        json!({
            "id": "openai",
            "config": {
                "kind": "openaiCompatible",
                "label": "My models",
                "baseUrl": "https://models.invalid/v1",
                "apiKey": {"provider": "op", "reference": "op://Vault/Item/field"},
            },
        }),
    )
    .await;
    assert_eq!(tag_of(&error), "TextGeneratorError");
    assert_eq!(
        error.get("detail").and_then(Value::as_str),
        Some(
            "Could not read the credential from the secret provider \"op\". Unlock or fix it in Settings, then try again."
        )
    );
}

// ── The pinned wire samples ──────────────────────────────────────────

/// Every sample whose reply holds no temp path and no clock reading, so this
/// test can produce it again. `tools/verify-misc_ops.mjs` decodes the whole
/// fixture with the original TypeScript schemas; this keeps the samples it
/// decodes honest about what the family answers.
#[tokio::test]
async fn the_pinned_samples_are_what_the_family_answers() {
    let samples: Value = serde_json::from_str(include_str!("../fixtures/misc_ops-wire.json"))
        .expect("the fixture parses");
    let (_root, state) = state_dir();
    write(
        &state.join("workspace").join("projects.json"),
        &json!({"projects": [{"projectId": "project-1", "workspaceRoot": "/work/widgets"}]})
            .to_string(),
    );
    let ctx = context(&state, &ALL_SCOPES);

    let cases: Vec<(&str, &str, Value, &[&str])> = vec![
        (
            "agentSessionImportProjectNotFound",
            "agentSessions.import",
            json!({"projectId": "missing"}),
            &ALL_SCOPES,
        ),
        (
            "agentSessionImportProjectChanged",
            "agentSessions.import",
            json!({"projectId": "project-1", "expectedWorkspaceRoot": "/work/other"}),
            &ALL_SCOPES,
        ),
        (
            "agentSessionImportUnavailable",
            "agentSessions.import",
            json!({"projectId": "project-1"}),
            &ALL_SCOPES,
        ),
        (
            "agentSessionImportInvalidPayload",
            "agentSessions.import",
            json!({"projectId": ""}),
            &ALL_SCOPES,
        ),
        (
            "agentFeedbackRequestNotFound",
            "agentFeedback.answerRequest",
            json!({"threadId": "thread-1", "turnItemId": "item-1", "answer": "decline"}),
            &ALL_SCOPES,
        ),
        (
            "guestShareDisabled",
            "guestShare.create",
            json!({"threadId": "thread-1"}),
            &ALL_SCOPES,
        ),
        (
            "secretRequestNotFound",
            "secrets.answerRequest",
            json!({"threadId": "t", "turnItemId": "i", "answer": {"type": "decline"}}),
            &ALL_SCOPES,
        ),
        (
            "serverCommitDesktopUpdateUnavailable",
            "server.commitDesktopUpdate",
            json!({"requestId": "request-1"}),
            &ALL_SCOPES,
        ),
        (
            "serverUpdateServerUnmanaged",
            "server.updateServer",
            json!({"targetVersion": "9.9.9"}),
            &ALL_SCOPES,
        ),
        (
            "serverUpdateServerWithProgressUnmanaged",
            "server.updateServerWithProgress",
            json!({"targetVersion": "9.9.9"}),
            &ALL_SCOPES,
        ),
        (
            "serverListTextGeneratorModelsMissing",
            "server.listTextGeneratorModels",
            json!({"id": "openai"}),
            &ALL_SCOPES,
        ),
        (
            "threadHandoffOptionsNotFound",
            "threadHandoff.options",
            json!({"threadId": "thread-1"}),
            &ALL_SCOPES,
        ),
        (
            "threadHandoffStartNotFound",
            "threadHandoff.start",
            json!({"threadId": "thread-1", "environmentId": "env-1"}),
            &ALL_SCOPES,
        ),
        (
            "threadHandoffAdoptNotFound",
            "threadHandoff.adopt",
            json!({"threadId": "thread-1"}),
            &ALL_SCOPES,
        ),
        (
            "threadHandoffCancelNotFound",
            "threadHandoff.cancel",
            json!({"threadId": "thread-1"}),
            &ALL_SCOPES,
        ),
        (
            "missingScope",
            "cloud.getRelayClientStatus",
            json!({}),
            &["orchestration:read"],
        ),
    ];

    for (name, tag, payload, scopes) in cases {
        let sample = samples
            .get(name)
            .unwrap_or_else(|| panic!("the fixture holds {name}"));
        assert_eq!(sample.get("method").and_then(Value::as_str), Some(tag));
        let scoped = context(&state, scopes);
        let reply = failure(&scoped, tag, payload).await;
        assert_eq!(&reply, sample.get("reply").unwrap(), "{name}");
    }

    // The guest link's other reason comes from settings.
    write(
        &state.join("settings.json"),
        &json!({"guestSharingEnabled": true}).to_string(),
    );
    let reply = failure(&ctx, "guestShare.create", json!({"threadId": "thread-1"})).await;
    assert_eq!(
        &reply,
        samples
            .pointer("/guestShareConnectUnavailable/reply")
            .unwrap()
    );
}

#[tokio::test]
async fn the_pinned_relay_samples_are_what_the_family_answers() {
    let _guard = GATE.lock().await;
    let samples: Value =
        serde_json::from_str(include_str!("../fixtures/misc_ops-wire.json")).unwrap();
    let (root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);

    with_override(Some(&root.path().join("nowhere").join("cloudflared")));
    let status = ok(&ctx, "cloud.getRelayClientStatus", json!({})).await;
    let error = failure(&ctx, "cloud.installRelayClient", json!({})).await;
    with_override(None);

    assert_eq!(
        &status,
        samples.pointer("/relayClientStatusMissing/reply").unwrap()
    );
    assert_eq!(
        &error,
        samples
            .pointer("/relayClientInstallOverrideMissing/reply")
            .unwrap()
    );
}

// ── Triage ───────────────────────────────────────────────────────────

#[tokio::test]
async fn preparing_a_triage_session_writes_its_context_and_playbook() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let result = ok(
        &ctx,
        "server.prepareTriage",
        json!({"client": {"label": "T3 Code for macOS", "surface": "desktop"}}),
    )
    .await;

    let prompt = result
        .get("prompt")
        .and_then(Value::as_str)
        .expect("a prompt");
    assert!(prompt.starts_with("Read ["), "{prompt}");
    assert!(prompt.contains("triage-playbook.md"), "{prompt}");

    let sessions: Vec<PathBuf> = fs::read_dir(state.join("triage"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    let context_text = fs::read_to_string(sessions[0].join("context.md")).unwrap();
    assert!(context_text.contains("T3 Code for macOS"), "{context_text}");
    assert!(
        context_text.contains(&state.join("statev2.sqlite").to_string_lossy().to_string()),
        "{context_text}"
    );
    let playbook = fs::read_to_string(sessions[0].join("triage-playbook.md")).unwrap();
    assert!(playbook.contains("# T3 Code triage playbook"), "{playbook}");
}
