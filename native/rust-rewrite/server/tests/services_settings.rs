//! What a client observes from the settings family, in temp directories only.
//! The one process signalled here is a `sleep` this test spawns.

use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, SystemTime},
};

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, settings};

const ALL_SCOPES: [&str; 7] = [
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "access:write",
    "diagnostics:read",
    "environment:maintain",
];
const MARKER: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

fn context(state_dir: &Path, scopes: &[&str]) -> ServiceContext {
    ServiceContext {
        state_dir: state_dir.to_path_buf(),
        workspace_root: state_dir.parent().unwrap().to_path_buf(),
        granted_scopes: scopes.iter().map(|scope| scope.to_string()).collect(),
    }
}

/// A state directory named like the original's, inside a fresh temp dir.
fn state_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("userdata");
    fs::create_dir_all(&state).unwrap();
    (root, state)
}

async fn call(ctx: &ServiceContext, tag: &str, payload: Value) -> Dispatch {
    settings::dispatch(ctx, tag, &payload)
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

async fn stream(
    ctx: &ServiceContext,
    tag: &str,
) -> (Vec<Value>, tokio::sync::mpsc::Receiver<Vec<Value>>) {
    match call(ctx, tag, json!({})).await {
        Dispatch::Stream { initial, updates } => (initial, updates),
        _ => panic!("{tag} did not stream"),
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

fn age(path: &Path, days: u64) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(days * 86_400))
        .unwrap();
}

#[tokio::test]
async fn unknown_tags_are_left_to_other_families() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    assert!(
        settings::dispatch(&ctx, "server.getConfig", &json!({}))
            .await
            .is_none()
    );
    assert!(
        settings::dispatch(&ctx, "server.getUsageSummary", &json!({}))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn get_settings_reads_defaults_and_needs_orchestration_read() {
    let (_root, state) = state_dir();
    let settings = ok(
        &context(&state, &["orchestration:read"]),
        "server.getSettings",
        json!({}),
    )
    .await;
    assert_eq!(settings["enablePreviewTunnel"], true);
    assert_eq!(settings["sidebarAutoSettleAfterDays"], 7);
    assert_eq!(settings["idleCompaction"], "onReturn");
    assert_eq!(settings["cloudSpeechCredentials"]["openai"], "");
    assert!(
        !state.join("settings.json").exists(),
        "reading writes nothing"
    );

    let denied = failure(&context(&state, &[]), "server.getSettings", json!({})).await;
    assert_eq!(denied["_tag"], "EnvironmentAuthorizationError");
    assert_eq!(denied["requiredScope"], "orchestration:read");
    let invalid = failure(
        &context(&state, &ALL_SCOPES),
        "server.getSettings",
        json!([]),
    )
    .await;
    assert_eq!(invalid["_tag"], "RpcInvalidPayload");
}

#[tokio::test]
async fn update_settings_merges_and_writes_only_what_differs() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let patch = json!({"patch": {
        "enablePreviewTunnel": false,
        "storageCleanup": {"logsAfterDays": 3},
        "branchNamePrefix": "  feature/  ",
        "notASetting": 1
    }});
    let settings = ok(&ctx, "server.updateSettings", patch).await;
    assert_eq!(settings["enablePreviewTunnel"], false);
    assert_eq!(settings["storageCleanup"]["logsAfterDays"], 3);
    assert_eq!(
        settings["storageCleanup"]["worktreeKeepWhen"],
        "uncommitted-changes"
    );
    assert_eq!(settings["branchNamePrefix"], "feature/");
    assert!(settings.get("notASetting").is_none());
    let text = fs::read_to_string(state.join("settings.json")).unwrap();
    assert!(
        text.ends_with("}\n") && text.contains("\n  \""),
        "pretty JSON: {text}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({
            "enablePreviewTunnel": false,
            "storageCleanup": {"logsAfterDays": 3},
            "branchNamePrefix": "feature/",
            "idleCompaction": "onReturn"
        })
    );

    // A second patch merges into the first; null on a nullable field stores null.
    ok(
        &ctx,
        "server.updateSettings",
        json!({"patch": {"storageCleanup": {"browserArtifactsAfterDays": 2}}}),
    )
    .await;
    ok(
        &ctx,
        "server.updateSettings",
        json!({"patch": {"sidebarAutoSettleAfterDays": null}}),
    )
    .await;
    let read = ok(&ctx, "server.getSettings", json!({})).await;
    assert_eq!(read["storageCleanup"]["logsAfterDays"], 3);
    assert_eq!(read["storageCleanup"]["browserArtifactsAfterDays"], 2);
    assert_eq!(read["sidebarAutoSettleAfterDays"], Value::Null);
    assert_eq!(
        read_json(&state.join("settings.json"))["sidebarAutoSettleAfterDays"],
        Value::Null
    );
}

#[tokio::test]
async fn update_settings_needs_the_scopes_its_patch_touches() {
    let (_root, state) = state_dir();
    let settings_only = context(&state, &["settings:write"]);
    let denied = failure(
        &settings_only,
        "server.updateSettings",
        json!({"patch": {"enablePreviewTunnel": false}}),
    )
    .await;
    assert_eq!(denied["requiredScope"], "access:write");
    let scripts = json!({"patch": {"defaultProjectScripts": []}});
    let denied = failure(&settings_only, "server.updateSettings", scripts.clone()).await;
    assert_eq!(denied["requiredScope"], "orchestration:operate");
    let reference = json!({"patch": {"cloudSpeechCredentials": {"openai": {"provider": "vault", "reference": "k"}}}});
    let denied = failure(&settings_only, "server.updateSettings", reference).await;
    assert_eq!(denied["requiredPermission"], "providers:manage");
    assert!(!state.join("settings.json").exists());

    let operate = context(&state, &["settings:write", "orchestration:operate"]);
    ok(&operate, "server.updateSettings", scripts).await;
    let denied = failure(
        &context(&state, &["orchestration:read"]),
        "server.updateSettings",
        json!({"patch": {}}),
    )
    .await;
    assert_eq!(denied["requiredPermission"], "settings:write");
}

#[tokio::test]
async fn update_settings_rejects_invalid_and_unsupported_patches() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    for payload in [
        json!({}),
        json!({"patch": []}),
        json!({"patch": {"enablePreviewTunnel": "yes"}}),
        json!({"patch": {"storageCleanup": {"logsAfterDays": 0}}}),
        json!({"patch": {"defaultRuntimeMode": "anything"}}),
    ] {
        let error = failure(&ctx, "server.updateSettings", payload.clone()).await;
        assert_eq!(error["_tag"], "RpcInvalidPayload", "{payload}");
    }
    let error = failure(
        &ctx,
        "server.updateSettings",
        json!({"patch": {"mcpServers": {}}}),
    )
    .await;
    assert_eq!(error["_tag"], "ServerSettingsError");
    assert_eq!(error["operation"], "normalize");
    assert!(
        error["cause"]["message"]
            .as_str()
            .unwrap()
            .contains("mcpServers")
    );
    assert!(!state.join("settings.json").exists());
}

#[tokio::test]
async fn voice_credentials_are_stored_as_secrets_and_never_echoed() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let saved = ok(
        &ctx,
        "server.updateSettings",
        json!({"patch": {"cloudSpeechCredentials": {"openai": "sk-secret"}}}),
    )
    .await;
    assert_eq!(saved["cloudSpeechCredentials"]["openai"], MARKER);
    let secret = state.join("secrets/voice-cloud-openai.bin");
    assert_eq!(fs::read_to_string(&secret).unwrap(), "sk-secret");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&secret).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(state.join("secrets"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    let file = fs::read_to_string(state.join("settings.json")).unwrap();
    assert!(!file.contains("sk-secret"));
    let read = ok(&ctx, "server.getSettings", json!({})).await;
    assert!(!read.to_string().contains("sk-secret"));
    assert_eq!(read["cloudSpeechCredentials"]["openai"], MARKER);

    // The marker keeps the secret; an empty value removes it.
    ok(
        &ctx,
        "server.updateSettings",
        json!({"patch": {"cloudSpeechCredentials": {"openai": MARKER}}}),
    )
    .await;
    assert_eq!(fs::read_to_string(&secret).unwrap(), "sk-secret");
    let cleared = ok(
        &ctx,
        "server.updateSettings",
        json!({"patch": {"cloudSpeechCredentials": {"openai": ""}}}),
    )
    .await;
    assert_eq!(cleared["cloudSpeechCredentials"]["openai"], "");
    assert!(!secret.exists());

    // A secret typed into the file by hand moves to the store on the next read.
    fs::write(
        state.join("settings.json"),
        r#"{"cloudSpeechCredentials": {"xai": "xai-key"}}"#,
    )
    .unwrap();
    let read = ok(&ctx, "server.getSettings", json!({})).await;
    assert_eq!(read["cloudSpeechCredentials"]["xai"], MARKER);
    assert_eq!(
        fs::read_to_string(state.join("secrets/voice-cloud-xai.bin")).unwrap(),
        "xai-key"
    );
    assert!(
        !fs::read_to_string(state.join("settings.json"))
            .unwrap()
            .contains("xai-key")
    );
}

#[tokio::test]
async fn hand_edited_settings_are_read_leniently_and_bad_ones_are_not_overwritten() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    fs::write(
        state.join("settings.json"),
        "{\n  // tunnel off\n  \"enablePreviewTunnel\": false,\n  \"responseStreamingMode\": \"token\",\n}\n",
    )
    .unwrap();
    let read = ok(&ctx, "server.getSettings", json!({})).await;
    assert_eq!(read["enablePreviewTunnel"], false);
    assert_eq!(read["responseStreamingMode"], "paragraph");

    let broken = "{\"enablePreviewTunnel\": tru";
    fs::write(state.join("settings.json"), broken).unwrap();
    let read = ok(&ctx, "server.getSettings", json!({})).await;
    assert_eq!(read["enablePreviewTunnel"], false, "restricted defaults");
    assert_eq!(read["requireConnectDeviceApproval"], true);
    let error = failure(
        &ctx,
        "server.updateSettings",
        json!({"patch": {"chatWidth": "wide"}}),
    )
    .await;
    assert_eq!(error["operation"], "read-file");
    assert_eq!(
        error["settingsPath"],
        state.join("settings.json").to_string_lossy().as_ref()
    );
    assert_eq!(
        fs::read_to_string(state.join("settings.json")).unwrap(),
        broken
    );
}

#[tokio::test]
async fn upserting_a_keybinding_keeps_inherited_defaults_and_removing_drops_it() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let path = state.join("keybindings.json");
    let result = ok(
        &ctx,
        "server.upsertKeybinding",
        json!({"key": " mod+shift+j ", "command": "terminal.toggle"}),
    )
    .await;
    let saved = read_json(&path);
    // The default mod+j for the same command is saved before the new rule.
    assert_eq!(
        saved,
        json!([
            {"key": "mod+j", "command": "terminal.toggle"},
            {"key": "mod+shift+j", "command": "terminal.toggle"}
        ])
    );
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .contains("{\n    \"key\": \"mod+j\",\n    \"command\"")
    );
    let toggles: Vec<&Value> = result["keybindings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|rule| rule["command"] == "terminal.toggle")
        .collect();
    assert_eq!(toggles.len(), 2);
    assert_eq!(result["issues"], json!([]));

    // Replacing the inherited default keeps the new rule; keys compare parsed.
    ok(
        &ctx,
        "server.upsertKeybinding",
        json!({"key": "ctrl+`", "command": "terminal.toggle", "replace": {"key": "mod+j", "command": "terminal.toggle"}}),
    )
    .await;
    assert_eq!(
        read_json(&path),
        json!([
            {"key": "mod+shift+j", "command": "terminal.toggle"},
            {"key": "ctrl+`", "command": "terminal.toggle"}
        ])
    );
    ok(
        &ctx,
        "server.removeKeybinding",
        json!({"key": "MOD + SHIFT + J", "command": "terminal.toggle"}),
    )
    .await;
    assert_eq!(
        read_json(&path),
        json!([{"key": "ctrl+`", "command": "terminal.toggle"}])
    );
}

#[tokio::test]
async fn keybinding_writes_keep_unknown_entries_and_refuse_bad_input() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let path = state.join("keybindings.json");
    fs::write(
        &path,
        "[\n  // from a newer build\n  {\"key\": \"mod+9\", \"command\": \"future.command\"},\n]\n",
    )
    .unwrap();
    let result = ok(
        &ctx,
        "server.upsertKeybinding",
        json!({"key": "mod+k", "command": "commandPalette.toggle", "when": "!terminalFocus"}),
    )
    .await;
    let saved = read_json(&path);
    assert_eq!(
        saved[0],
        json!({"key": "mod+9", "command": "future.command"})
    );
    assert_eq!(
        saved.as_array().unwrap().last().unwrap()["when"],
        "!terminalFocus"
    );
    assert_eq!(result["issues"][0]["kind"], "keybindings.invalid-entry");

    for payload in [
        json!({"key": "", "command": "terminal.toggle"}),
        json!({"key": "mod+k", "command": "rm -rf"}),
        json!({"key": "mod+k", "command": "terminal.toggle", "when": null}),
        json!({"key": "x".repeat(65), "command": "terminal.toggle"}),
    ] {
        let error = failure(&ctx, "server.upsertKeybinding", payload.clone()).await;
        assert_eq!(error["_tag"], "RpcInvalidPayload", "{payload}");
    }
    let denied = failure(
        &context(&state, &["orchestration:read"]),
        "server.removeKeybinding",
        json!({"key": "mod+k", "command": "terminal.toggle"}),
    )
    .await;
    assert_eq!(denied["requiredPermission"], "settings:write");

    fs::write(&path, "{\"not\": \"an array\"}").unwrap();
    let error = failure(
        &ctx,
        "server.removeKeybinding",
        json!({"key": "mod+k", "command": "terminal.toggle"}),
    )
    .await;
    assert_eq!(error["_tag"], "KeybindingsConfigParseError");
    assert_eq!(error["detail"], "expected JSON array");
    assert_eq!(error["configPath"], path.to_string_lossy().as_ref());
}

#[tokio::test]
async fn keybindings_refuse_to_drop_inherited_shortcuts_when_full() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let path = state.join("keybindings.json");
    let entries: Vec<Value> = (0..255)
        .map(|n| json!({"key": format!("unknown-{n}"), "command": "x.y"}))
        .collect();
    fs::write(&path, serde_json::to_string(&entries).unwrap()).unwrap();
    let error = failure(
        &ctx,
        "server.upsertKeybinding",
        json!({"key": "mod+shift+j", "command": "terminal.toggle"}),
    )
    .await;
    assert_eq!(
        error["detail"],
        "Not enough room to save this shortcut and its inherited shortcuts."
    );
    assert_eq!(
        read_json(&path).as_array().unwrap().len(),
        255,
        "file unchanged"
    );

    // Without inherited defaults the oldest entries make room instead.
    ok(
        &ctx,
        "server.upsertKeybinding",
        json!({"key": "mod+shift+j", "command": "script.build.run"}),
    )
    .await;
    let saved = read_json(&path);
    assert_eq!(saved.as_array().unwrap().len(), 256);
    assert_eq!(saved[0]["key"], "unknown-0");
}

#[tokio::test]
async fn host_resources_report_this_machine() {
    let (_root, state) = state_dir();
    let snapshot = ok(
        &context(&state, &["orchestration:read"]),
        "server.getHostResources",
        json!({}),
    )
    .await;
    assert!(snapshot["sampledAt"].as_u64().unwrap() > 1_600_000_000_000);
    assert!(snapshot["cpuCount"].as_u64().unwrap() >= 1);
    let total = snapshot["totalMemoryBytes"].as_u64().unwrap();
    assert!(snapshot["availableMemoryBytes"].as_u64().unwrap() <= total);
    if let Some(utilization) = snapshot["cpuUtilization"].as_f64() {
        assert!((0.0..=1.0).contains(&utilization));
    }
    if cfg!(target_os = "linux") {
        assert!(total > 0);
        assert!(
            snapshot["diskTotalBytes"].as_u64().unwrap()
                >= snapshot["diskFreeBytes"].as_u64().unwrap()
        );
    }
    let denied = failure(&context(&state, &[]), "server.getHostResources", json!({})).await;
    assert_eq!(denied["requiredScope"], "orchestration:read");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn process_diagnostics_list_and_signal_only_a_spawned_child() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    let diagnostics = ok(&ctx, "server.getProcessDiagnostics", json!({})).await;
    assert_eq!(diagnostics["serverPid"], std::process::id());
    assert_eq!(diagnostics["error"], json!({"_tag": "None"}));
    let entry = diagnostics["processes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["pid"] == pid)
        .expect("spawned child listed")
        .clone();
    assert_eq!(entry["depth"], 0);
    assert_eq!(entry["ppid"], std::process::id());
    assert!(entry["command"].as_str().unwrap().contains("sleep 30"));
    assert_eq!(entry["pgid"], json!({"_tag": "None"}));
    let started = entry["startTimeMs"].as_u64().unwrap();

    let refuse =
        |pid: u64, started: u64| json!({"pid": pid, "startTimeMs": started, "signal": "SIGKILL"});
    let own = ok(
        &ctx,
        "server.signalProcess",
        refuse(std::process::id().into(), 0),
    )
    .await;
    assert_eq!(own["signaled"], false);
    assert_eq!(
        own["message"]["value"],
        "Refusing to signal the T3 server process."
    );
    let stale = ok(
        &ctx,
        "server.signalProcess",
        refuse(pid.into(), started + 10_000),
    )
    .await;
    assert_eq!(stale["signaled"], false);
    assert_eq!(
        stale["message"]["value"],
        format!("Process {pid} no longer matches the selected process identity.")
    );
    // PID 1 is never a descendant, so it is refused without any signal sent.
    let foreign = ok(&ctx, "server.signalProcess", refuse(1, 0)).await;
    assert_eq!(foreign["signaled"], false);
    let denied = failure(
        &context(&state, &["diagnostics:read"]),
        "server.signalProcess",
        json!({"pid": pid, "startTimeMs": started, "signal": "SIGINT"}),
    )
    .await;
    assert_eq!(denied["requiredPermission"], "environment:maintain");
    let invalid = failure(
        &ctx,
        "server.signalProcess",
        json!({"pid": pid, "startTimeMs": started, "signal": "SIGTERM"}),
    )
    .await;
    assert_eq!(invalid["_tag"], "RpcInvalidPayload");
    assert!(child.try_wait().unwrap().is_none(), "nothing signalled yet");

    let signalled = ok(
        &ctx,
        "server.signalProcess",
        json!({"pid": pid, "startTimeMs": started, "signal": "SIGINT"}),
    )
    .await;
    assert_eq!(
        signalled,
        json!({"pid": pid, "signal": "SIGINT", "signaled": true, "message": {"_tag": "None"}})
    );
    let status = child.wait().unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(status.signal(), Some(2));
}

#[tokio::test]
async fn database_storage_streams_the_database_layout_read_only() {
    let (_root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let (initial, _updates) = stream(&ctx, "server.getDatabaseStorage").await;
    assert_eq!(initial, vec![Value::Null], "no database yet");
    assert!(!state.join("statev2.sqlite").exists(), "nothing created");

    let database = rusqlite::Connection::open(state.join("statev2.sqlite")).unwrap();
    database.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; CREATE TABLE t (x BLOB); INSERT INTO t VALUES (zeroblob(100000)); DELETE FROM t;").unwrap();
    drop(database);
    let (initial, _updates) = stream(&ctx, "server.getDatabaseStorage").await;
    let status = &initial[0];
    assert_eq!(status["incrementalVacuumEnabled"], true);
    assert_eq!(status["canReclaim"], false);
    assert!(status["databaseBytes"].as_u64().unwrap() > 0);
    assert!(status["reclaimableBytes"].as_u64().unwrap() > 0);
    let base = state.parent().unwrap().to_string_lossy().into_owned();
    assert!(
        status["compactCommand"]
            .as_str()
            .unwrap()
            .starts_with("t3 doctor --base-dir ")
    );
    assert!(status["compactCommand"].as_str().unwrap().contains(&base));

    // doctor --base-dir only targets <base>/userdata, so another home reports nothing.
    let other = tempfile::tempdir().unwrap();
    fs::copy(
        state.join("statev2.sqlite"),
        other.path().join("statev2.sqlite"),
    )
    .unwrap();
    let (initial, _updates) = stream(
        &context(other.path(), &ALL_SCOPES),
        "server.getDatabaseStorage",
    )
    .await;
    assert_eq!(initial, vec![Value::Null]);
    let denied = failure(
        &context(&state, &[]),
        "server.getDatabaseStorage",
        json!({}),
    )
    .await;
    assert_eq!(denied["requiredScope"], "orchestration:read");
}

#[tokio::test]
async fn storage_cleanup_removes_expired_files_and_publishes_the_report() {
    let (root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let logs = state.join("logs/provider");
    let artifacts = state.join("browser-artifacts");
    fs::create_dir_all(&logs).unwrap();
    fs::create_dir_all(artifacts.join("nested")).unwrap();
    for (path, days) in [
        (logs.join("events.log.1"), 5),
        (state.join("logs/server.trace.ndjson.2"), 5),
        (state.join("logs/server.log"), 5),
        (state.join("logs/server.log.3"), 0),
        (artifacts.join("old.png"), 5),
        (artifacts.join("new.png"), 0),
        (artifacts.join("nested/old.png"), 5),
    ] {
        fs::write(&path, b"12345").unwrap();
        age(&path, days);
    }
    let outside = root.path().join("outside.log.1");
    fs::write(&outside, b"keep").unwrap();
    age(&outside, 5);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, state.join("logs/link.log.1")).unwrap();

    let (initial, mut updates) = stream(&ctx, "server.getStorageCleanupReport").await;
    assert_eq!(initial, vec![Value::Null]);
    let unset = ok(&ctx, "server.runStorageCleanup", json!({})).await;
    assert_eq!(
        unset["entries"],
        json!([]),
        "nothing runs without retention days"
    );
    assert_eq!(updates.recv().await.unwrap()[0], unset);

    ok(
        &ctx,
        "server.updateSettings",
        json!({"patch": {"storageCleanup": {"logsAfterDays": 1, "browserArtifactsAfterDays": 1}}}),
    )
    .await;
    let report = ok(&ctx, "server.runStorageCleanup", json!({})).await;
    assert_eq!(report["trigger"], "manual");
    assert_eq!(
        report["counts"],
        json!({"removed": 2, "kept": 0, "failed": 0})
    );
    assert_eq!(report["bytesFreed"], 15);
    assert_eq!(report["omittedCount"], 0);
    let reasons: Vec<&str> = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        ["Removed 1 browser artifact", "Removed 2 rotated logs"]
    );
    assert_eq!(report["entries"][1]["files"], 2);
    assert_eq!(report["entries"][1]["path"], Value::Null);
    assert_eq!(updates.recv().await.unwrap()[0], report);

    assert!(!logs.join("events.log.1").exists());
    assert!(!state.join("logs/server.trace.ndjson.2").exists());
    assert!(state.join("logs/server.log").exists(), "active logs stay");
    assert!(
        state.join("logs/server.log.3").exists(),
        "recent rotations stay"
    );
    assert!(!artifacts.join("old.png").exists());
    assert!(artifacts.join("new.png").exists());
    assert!(
        artifacts.join("nested/old.png").exists(),
        "artifacts are top level only"
    );
    assert!(outside.exists(), "symlinks are not followed");

    let again = ok(&ctx, "server.runStorageCleanup", json!({})).await;
    assert_eq!(again["entries"][0]["reason"], "No expired files");
    assert_eq!(again["entries"][0]["bytes"], Value::Null);
    let denied = failure(
        &context(&state, &["orchestration:read"]),
        "server.runStorageCleanup",
        json!({}),
    )
    .await;
    assert_eq!(denied["requiredPermission"], "settings:write");
}

#[tokio::test]
async fn runtime_mode_limits_read_claude_project_settings_inside_the_workspace() {
    let (root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let project = root.path().join("project");
    fs::create_dir_all(project.join(".claude")).unwrap();
    let input =
        |instance: &str, cwd: &Path| json!({"instanceId": instance, "cwd": cwd.to_string_lossy()});
    let none = ok(
        &ctx,
        "server.getProviderRuntimeModeLimits",
        input("claudeAgent", &project),
    )
    .await;
    assert_eq!(none, json!({"limits": []}));
    fs::write(
        project.join(".claude/settings.local.json"),
        r#"{"permissions": {"disableAutoMode": "disable"}}"#,
    )
    .unwrap();
    let limited = ok(
        &ctx,
        "server.getProviderRuntimeModeLimits",
        input("claudeAgent", &project),
    )
    .await;
    assert_eq!(
        limited,
        json!({"limits": [{"mode": "auto", "reason": "project-settings"}]})
    );
    let codex = ok(
        &ctx,
        "server.getProviderRuntimeModeLimits",
        input("codex", &project),
    )
    .await;
    assert_eq!(codex, json!({"limits": []}));
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(outside.path().join(".claude")).unwrap();
    fs::write(
        outside.path().join(".claude/settings.json"),
        r#"{"disableAutoMode": "disable"}"#,
    )
    .unwrap();
    let elsewhere = ok(
        &ctx,
        "server.getProviderRuntimeModeLimits",
        input("claudeAgent", outside.path()),
    )
    .await;
    assert_eq!(
        elsewhere,
        json!({"limits": []}),
        "folders outside the workspace are not read"
    );

    let invalid = failure(
        &ctx,
        "server.getProviderRuntimeModeLimits",
        json!({"instanceId": "9 bad", "cwd": "x"}),
    )
    .await;
    assert_eq!(invalid["_tag"], "RpcInvalidPayload");
    let denied = failure(
        &context(&state, &[]),
        "server.getProviderRuntimeModeLimits",
        input("claudeAgent", &project),
    )
    .await;
    assert_eq!(denied["requiredScope"], "orchestration:read");
}

/// Same keys and JSON kinds, recursively; arrays compare their first element.
fn same_shape(actual: &Value, pinned: &Value, at: &str) {
    match (actual, pinned) {
        (Value::Object(a), Value::Object(p)) => {
            let (mut ak, mut pk): (Vec<_>, Vec<_>) = (a.keys().collect(), p.keys().collect());
            ak.sort();
            pk.sort();
            assert_eq!(ak, pk, "keys at {at}");
            for (key, value) in a {
                same_shape(value, &p[key], &format!("{at}.{key}"));
            }
        }
        (Value::Array(a), Value::Array(p)) => {
            if let (Some(a), Some(p)) = (a.first(), p.first()) {
                same_shape(a, p, &format!("{at}[0]"));
            }
        }
        (Value::Number(_), Value::Number(_))
        | (Value::String(_), Value::String(_))
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Null, Value::Null) => {}
        _ => panic!("kind differs at {at}: {actual} vs {pinned}"),
    }
}

/// One response per method; `T3_SETTINGS_SAMPLES_OUT` writes them out for
/// decoding with the original contracts (see tasks/RUST-SWARM-SETTINGS.md).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn wire_samples_match_the_pinned_fixture() {
    let (root, state) = state_dir();
    let ctx = context(&state, &ALL_SCOPES);
    let project = root.path().join("project");
    fs::create_dir_all(project.join(".claude")).unwrap();
    fs::write(
        project.join(".claude/settings.json"),
        r#"{"disableAutoMode": "disable"}"#,
    )
    .unwrap();
    fs::create_dir_all(state.join("logs")).unwrap();
    fs::write(state.join("logs/a.log.1"), b"x").unwrap();
    age(&state.join("logs/a.log.1"), 3);
    rusqlite::Connection::open(state.join("statev2.sqlite"))
        .unwrap()
        .execute_batch("CREATE TABLE t (x)")
        .unwrap();
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();

    let update = ok(
        &ctx,
        "server.updateSettings",
        json!({"patch": {
            "storageCleanup": {"logsAfterDays": 1},
            "cloudSpeechCredentials": {"openai": "sk-sample"}
        }}),
    )
    .await;
    let diagnostics = ok(&ctx, "server.getProcessDiagnostics", json!({})).await;
    let entry = diagnostics["processes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["pid"] == child.id())
        .cloned()
        .unwrap();
    let signal = ok(
        &ctx,
        "server.signalProcess",
        json!({"pid": entry["pid"], "startTimeMs": entry["startTimeMs"], "signal": "SIGKILL"}),
    )
    .await;
    let refused = ok(
        &ctx,
        "server.signalProcess",
        json!({"pid": std::process::id(), "startTimeMs": 0, "signal": "SIGINT"}),
    )
    .await;
    child.wait().unwrap();
    let samples = json!({
        "server.getSettings": ok(&ctx, "server.getSettings", json!({})).await,
        "server.updateSettings": update,
        "server.upsertKeybinding": ok(&ctx, "server.upsertKeybinding", json!({"key": "mod+shift+j", "command": "terminal.toggle", "when": "terminalFocus && !composerFocus"})).await,
        "server.removeKeybinding": ok(&ctx, "server.removeKeybinding", json!({"key": "mod+j", "command": "terminal.toggle"})).await,
        "server.getHostResources": ok(&ctx, "server.getHostResources", json!({})).await,
        "server.getProcessDiagnostics": diagnostics,
        "server.signalProcess": signal,
        "server.signalProcess (refused)": refused,
        "server.getDatabaseStorage": stream(&ctx, "server.getDatabaseStorage").await.0[0].clone(),
        "server.runStorageCleanup": ok(&ctx, "server.runStorageCleanup", json!({})).await,
        "server.getStorageCleanupReport": stream(&ctx, "server.getStorageCleanupReport").await.0[0].clone(),
        "server.getProviderRuntimeModeLimits": ok(&ctx, "server.getProviderRuntimeModeLimits", json!({"instanceId": "claudeAgent", "cwd": project.to_string_lossy()})).await,
        "errors": {
            "ServerSettingsError": failure(&ctx, "server.updateSettings", json!({"patch": {"textGenerators": {}}})).await,
            "EnvironmentAuthorizationError": failure(&context(&state, &[]), "server.getSettings", json!({})).await,
        },
    });
    fs::write(state.join("keybindings.json"), "{}").unwrap();
    let keybinding_error = failure(
        &ctx,
        "server.removeKeybinding",
        json!({"key": "mod+j", "command": "terminal.toggle"}),
    )
    .await;
    let mut samples = samples;
    samples["errors"]["KeybindingsConfigError"] = keybinding_error;
    assert!(!samples.to_string().contains("sk-sample"));
    if let Ok(out) = std::env::var("T3_SETTINGS_SAMPLES_OUT") {
        fs::write(out, serde_json::to_string_pretty(&samples).unwrap()).unwrap();
    }
    let pinned: Value =
        serde_json::from_str(include_str!("../fixtures/services-settings-samples.json")).unwrap();
    same_shape(&samples, &pinned, "$");
}
