//! What a client observes from the provider-management family, in temp
//! directories only. Expected replies come from
//! fixtures/provider-management-wire.json, which
//! tools/verify-provider-management-wire.mjs checks against the original.

use std::{fs, path::Path, sync::LazyLock};

use serde_json::{Value, json};
use t3_native_server::services::orchestration::db::Store;
use t3_native_server::services::{
    Dispatch, OWNER_PERMISSIONS, ServiceContext, provider_management,
};

static FIXTURE: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../fixtures/provider-management-wire.json")).unwrap()
});

fn reply(name: &str) -> &'static Value {
    &FIXTURE["replies"][name]
}

fn context(state_dir: &Path, scopes: &[&str]) -> ServiceContext {
    ServiceContext {
        state_dir: state_dir.to_path_buf(),
        workspace_root: state_dir.parent().unwrap().to_path_buf(),
        granted_scopes: scopes.iter().map(|scope| scope.to_string()).collect(),
    }
}

/// `<root>/userdata`, with settings, one project and three threads.
fn state() -> (tempfile::TempDir, ServiceContext) {
    let root = tempfile::tempdir().unwrap();
    let state_dir = root.path().join("userdata");
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(
        state_dir.join("settings.json"),
        json!({
            "providerInstances": {
                "acp1": {"driver": "acpRegistry", "config": {"agentId": " example-agent "}},
                "acpLocal": {"driver": "acpRegistry", "config": {"source": "local", "agentId": "local-agent"}},
                "weird": {"driver": "notBuiltIn"}
            }
        })
        .to_string(),
    )
    .unwrap();
    let store = Store::open(&state_dir).unwrap();
    store
        .connection()
        .execute_batch(
            r#"
            INSERT INTO projection_projects
              (project_id, title, workspace_root, scripts_json, created_at, updated_at,
               has_custom_title, tracked_folders_json)
            VALUES ('p1', 'Demo', '/work/demo', '[]', '2026-01-01T00:00:00.000Z',
                    '2026-01-02T00:00:00.000Z', 1, '[]');
            INSERT INTO projection_projects
              (project_id, title, workspace_root, scripts_json, created_at, updated_at,
               has_custom_title, tracked_folders_json, deleted_at)
            VALUES ('p-deleted', 'Gone', '/work/gone', '[]', '2026-01-01T00:00:00.000Z',
                    '2026-01-02T00:00:00.000Z', 1, '[]', '2026-01-03T00:00:00.000Z');
            "#,
        )
        .unwrap();
    for (thread, active) in [("t1", None), ("t2", None), ("t3", Some("pt-3a"))] {
        store
            .connection()
            .execute(
                "INSERT INTO orchestration_v2_projection_threads
                  (thread_id, project_id, title, default_provider, runtime_mode,
                   interaction_mode, created_at, updated_at, payload_json)
                 VALUES (?1, 'p1', 'T', 'codex', 'local', 'chat', '2026-01-01T00:00:00.000Z',
                         '2026-01-01T00:00:00.000Z', ?2)",
                rusqlite::params![
                    thread,
                    json!({"id": thread, "activeProviderThreadId": active}).to_string()
                ],
            )
            .unwrap();
    }
    for (id, thread, ordinal, session) in [
        ("pt-2", "t2", 1, Some("ps-2")),
        ("pt-3a", "t3", 1, None),
        ("pt-3b", "t3", 2, Some("ps-3")),
    ] {
        store
            .connection()
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_threads
                  (provider_thread_id, thread_id, provider, provider_session_id, status,
                   first_run_ordinal, updated_at, payload_json)
                 VALUES (?1, ?2, 'codex', ?3, 'idle', ?4, '2026-01-01T00:00:00.000Z', ?5)",
                rusqlite::params![
                    id,
                    thread,
                    session,
                    ordinal,
                    json!({"id": id, "providerSessionId": session}).to_string()
                ],
            )
            .unwrap();
    }
    let ctx = context(&state_dir, OWNER_PERMISSIONS);
    (root, ctx)
}

async fn call(ctx: &ServiceContext, tag: &str, payload: Value) -> Option<Dispatch> {
    provider_management::dispatch(ctx, tag, &payload).await
}

async fn success(ctx: &ServiceContext, tag: &str, payload: Value) -> Value {
    match call(ctx, tag, payload).await {
        Some(Dispatch::Success(value)) => value,
        Some(Dispatch::Failure(error)) => panic!("{tag} failed: {error}"),
        _ => panic!("{tag} was not answered"),
    }
}

async fn failure(ctx: &ServiceContext, tag: &str, payload: Value) -> Value {
    match call(ctx, tag, payload).await {
        Some(Dispatch::Failure(error)) => error,
        Some(Dispatch::Success(value)) => panic!("{tag} succeeded: {value}"),
        _ => panic!("{tag} was not answered"),
    }
}

async fn assert_reply(ctx: &ServiceContext, name: &str, payload: Value) {
    let expected = reply(name);
    let method = expected["method"].as_str().unwrap();
    if let Some(value) = expected.get("success") {
        assert_eq!(&success(ctx, method, payload).await, value, "{name}");
    } else {
        assert_eq!(
            &failure(ctx, method, payload).await,
            &expected["failure"],
            "{name}"
        );
    }
}

async fn assert_unanswered(ctx: &ServiceContext, tag: &str, payload: Value) {
    assert!(
        call(ctx, tag, payload).await.is_none(),
        "{tag} was answered"
    );
}

#[tokio::test]
async fn decodes_payloads_as_the_original_schemas_do() {
    let (_root, ctx) = state();
    for case in FIXTURE["payloads"].as_array().unwrap() {
        let method = case["method"].as_str().unwrap();
        let rejected = matches!(
            call(&ctx, method, case["payload"].clone()).await,
            Some(Dispatch::Failure(ref error)) if error["_tag"] == "RpcInvalidPayload"
        );
        assert_eq!(rejected, !case["valid"].as_bool().unwrap(), "{case}");
    }
}

#[tokio::test]
async fn decodes_before_checking_scope() {
    let (_root, owner) = state();
    let reader = context(&owner.state_dir, &["orchestration:read"]);
    let invalid = failure(&reader, "server.setAcpRegistryProvider", json!({})).await;
    assert_eq!(invalid["_tag"], "RpcInvalidPayload");
    let payload = json!({
        "instanceId": "acp1", "projectId": "p1", "providerId": "openai",
        "apiType": "responses", "baseUrl": "https://api.example.com"
    });
    assert_reply(&reader, "scopeDenied", payload).await;
    assert_unanswered(&owner, "provider.mcpSignIn.start", json!({})).await;
}

#[tokio::test]
async fn no_url_sign_in_is_ever_pending() {
    let (_root, ctx) = state();
    let payload = json!({"instanceId": "acp1", "elicitationId": "e1"});
    assert_reply(&ctx, "urlAuthNotPending", payload).await;
}

#[tokio::test]
async fn acp_methods_answer_missing_projects_and_instances() {
    let (_root, ctx) = state();
    let missing_project = json!({"instanceId": "acp1", "projectId": "p-missing"});
    assert_reply(&ctx, "projectNotFound", missing_project).await;
    let deleted = failure(
        &ctx,
        "server.deleteAcpRegistrySession",
        json!({"instanceId": "acp1", "projectId": "p-deleted", "sessionId": "s1"}),
    )
    .await;
    assert_eq!(deleted["reason"], "project_not_found");

    let set = |instance: &str| {
        json!({
            "instanceId": instance, "projectId": "p1", "providerId": "openai",
            "apiType": "responses", "baseUrl": "https://api.example.com"
        })
    };
    assert_reply(&ctx, "instanceNotFound", set("ghost")).await;
    for instance in ["acpRegistry", "weird"] {
        let error = failure(&ctx, "server.setAcpRegistryProvider", set(instance)).await;
        assert_eq!(error["reason"], "instance_not_found", "{instance}");
    }
    let logout = failure(
        &ctx,
        "server.logoutAcpRegistry",
        json!({"instanceId": " ghost "}),
    )
    .await;
    assert_eq!(logout["message"], "Provider instance ghost was not found.");

    // A configured instance needs the live agent, which this server does not run.
    for (tag, payload) in [
        (
            "server.listAcpRegistrySessions",
            json!({"instanceId": "acp1", "projectId": "p1"}),
        ),
        (
            "server.listAcpRegistryProviders",
            json!({"instanceId": "codex", "projectId": "p1"}),
        ),
        ("server.setAcpRegistryProvider", set("acp1")),
        ("server.logoutAcpRegistry", json!({"instanceId": "acp1"})),
    ] {
        assert_unanswered(&ctx, tag, payload).await;
    }
}

#[tokio::test]
async fn setup_methods_refuse_unknown_and_unsupported_instances() {
    let (_root, ctx) = state();
    assert_reply(&ctx, "installUnavailable", json!({"instanceId": "cursor"})).await;
    let cancel = failure(
        &ctx,
        "provider.install.cancel",
        json!({"instanceId": "acp1", "operationId": "op"}),
    )
    .await;
    assert_eq!(cancel["operation"], "cancel-install");
    assert_unanswered(
        &ctx,
        "provider.install.remove",
        json!({"instanceId": "codex"}),
    )
    .await;

    assert_reply(&ctx, "authUnavailable", json!({"instanceId": "ghost"})).await;
    let export = failure(
        &ctx,
        "provider.chatgpt.reconnect-profile",
        json!({"instanceId": "weird", "methodId": "m"}),
    )
    .await;
    assert_eq!(export["operation"], "export");
    assert_unanswered(
        &ctx,
        "provider.auth.start",
        json!({"instanceId": "claudeAgent"}),
    )
    .await;

    assert_reply(&ctx, "resetCreditNotFound", json!({"instanceId": "ghost"})).await;
    assert_unanswered(
        &ctx,
        "provider.consumeResetCredit",
        json!({"instanceId": "codex"}),
    )
    .await;
    assert_unanswered(
        &ctx,
        "provider.consumeResetCredit",
        json!({"sourceId": "s", "accountId": "a", "creditId": "c"}),
    )
    .await;
}

#[tokio::test]
async fn feedback_reports_no_live_provider_session() {
    let (_root, ctx) = state();
    assert_reply(&ctx, "feedbackNoSession", json!({"threadId": "t1"})).await;
    assert_reply(&ctx, "feedbackNotRunning", json!({"threadId": " t2 "})).await;
    assert_reply(
        &ctx,
        "feedbackThreadMissing",
        json!({"threadId": "t-missing"}),
    )
    .await;
    // The active provider thread is chosen over the latest one.
    let active = failure(&ctx, "provider.uploadFeedback", json!({"threadId": "t3"})).await;
    assert_eq!(
        active["cause"],
        "No provider session has run in this thread yet."
    );
}

#[tokio::test]
async fn uninstall_removes_only_unreferenced_platform_binaries() {
    let (root, ctx) = state();
    let tools = root.path().join("tools");
    let payload = |agent: &str| json!({"agentId": agent});

    assert_reply(&ctx, "uninstallNothingCached", payload(" example-agent ")).await;

    let referenced = tools.join("example-agent/1.0.0/linux-x86_64");
    fs::create_dir_all(&referenced).unwrap();
    assert_reply(&ctx, "uninstallNothingCached", payload("example-agent")).await;
    assert!(referenced.exists());

    let settings = ctx.state_dir.join("settings.json");
    fs::write(&settings, json!({}).to_string()).unwrap();
    fs::write(tools.join("example-agent/1.0.0/README"), "kept").unwrap();
    fs::create_dir_all(tools.join("example-agent/2.0.0/darwin-aarch64-musl")).unwrap();
    fs::write(tools.join("example-agent/2.0.0/linux-arm64"), "kept").unwrap();
    fs::create_dir_all(tools.join("example-agent/3.0.0/windows-x86_64")).unwrap();
    assert_reply(&ctx, "uninstallRemoved", payload("example-agent")).await;
    assert!(!referenced.exists());
    assert!(tools.join("example-agent/1.0.0/README").exists());
    assert!(
        !tools
            .join("example-agent/2.0.0/darwin-aarch64-musl")
            .exists()
    );
    assert!(tools.join("example-agent/2.0.0/linux-arm64").exists());
    assert!(!tools.join("example-agent/3.0.0").exists());

    fs::remove_dir_all(tools.join("example-agent")).unwrap();
    fs::create_dir_all(tools.join("example-agent/1.0.0/linux-aarch64")).unwrap();
    assert_reply(&ctx, "uninstallRemoved", payload("example-agent")).await;
    assert!(!tools.join("example-agent").exists());

    // A local-source instance does not hold the managed binary.
    fs::write(
        &settings,
        json!({"providerInstances": {"acpLocal": {"driver": "acpRegistry",
            "config": {"source": "local", "agentId": "example-agent"}}}})
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(tools.join("example-agent/1.0.0/linux-x86_64")).unwrap();
    assert_reply(&ctx, "uninstallRemoved", payload("example-agent")).await;

    fs::write(tools.join("example-agent"), "not a directory").unwrap();
    let broken = failure(
        &ctx,
        "server.uninstallAcpRegistryManagedBinary",
        payload("example-agent"),
    )
    .await;
    assert_eq!(
        broken,
        json!({
            "_tag": "AcpRegistryOperationError",
            "reason": "install_failed",
            "message": "Could not remove managed binaries for ACP Registry agent example-agent.",
        })
    );
}
