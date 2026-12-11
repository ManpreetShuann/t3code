//! `server.updateSettings` with a `providerInstanceMutation`: the
//! `operation`-tagged create, upsert and remove of one provider instance.

use std::path::Path;

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, settings};

fn context(state_dir: &Path, scopes: &[&str]) -> ServiceContext {
    ServiceContext {
        state_dir: state_dir.to_path_buf(),
        workspace_root: state_dir.to_path_buf(),
        granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
    }
}

const MANAGE: [&str; 2] = ["providers:manage", "orchestration:read"];

async fn update(ctx: &ServiceContext, payload: Value) -> Result<Value, Value> {
    match settings::dispatch(ctx, "server.updateSettings", &payload)
        .await
        .expect("owned tag")
    {
        Dispatch::Success(value) => Ok(value),
        Dispatch::Failure(error) => Err(error),
        Dispatch::Stream { .. } => panic!("streamed"),
    }
}

fn mutation(operation: &str, id: &str, instance: Value) -> Value {
    let mut mutation = json!({"operation": operation, "instanceId": id});
    if !instance.is_null() {
        mutation["instance"] = instance;
    }
    json!({"patch": {}, "providerInstanceMutation": mutation})
}

fn stored(state_dir: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(state_dir.join("settings.json")).unwrap())
        .unwrap()
}

#[tokio::test]
async fn create_upsert_and_remove_change_one_instance() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path(), &MANAGE);
    let created = update(
        &ctx,
        mutation(
            "create",
            "atlas",
            json!({
                "driver": " acpRegistry ", "displayName": " Atlas ", "enabled": false,
                "config": {"agentId": "atlas"}, "ignored": true,
                "environment": [{"name": "TOKEN", "value": "x"}],
            }),
        ),
    )
    .await
    .unwrap();
    let expected = json!({
        "driver": "acpRegistry", "displayName": "Atlas", "enabled": false,
        "config": {"agentId": "atlas"},
        "environment": [{"name": "TOKEN", "value": "x", "sensitive": false}],
    });
    assert_eq!(stored(dir.path())["providerInstances"]["atlas"], expected);
    assert_eq!(
        created["providerInstances"]["atlas"]["driver"],
        "acpRegistry"
    );

    update(
        &ctx,
        mutation(
            "upsert",
            "atlas",
            json!({"driver": "acpRegistry", "enabled": true}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        stored(dir.path())["providerInstances"]["atlas"],
        json!({"driver": "acpRegistry", "enabled": true})
    );

    update(&ctx, mutation("remove", "atlas", Value::Null))
        .await
        .unwrap();
    assert!(
        stored(dir.path())["providerInstances"]
            .get("atlas")
            .is_none()
    );
}

#[tokio::test]
async fn creating_over_an_existing_id_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path(), &MANAGE);
    let body = mutation("create", "atlas", json!({"driver": "acpRegistry"}));
    update(&ctx, body.clone()).await.unwrap();
    let error = update(&ctx, body).await.unwrap_err();
    assert_eq!(error["_tag"], "ServerSettingsError");
    assert_eq!(error["operation"], "create-provider-instance");
    assert_eq!(error["providerInstanceId"], "atlas");
    assert!(error.get("cause").is_none());
}

#[tokio::test]
async fn removing_a_custom_instance_clears_its_project_switches() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = context(dir.path(), &MANAGE);
    std::fs::write(
        dir.path().join("settings.json"),
        json!({
            "providerInstances": {
                "atlas": {"driver": "acpRegistry"},
                "codex": {"driver": "codex"},
            },
            "projectSettingsOverrides": {"p1": {"providerInstances": {
                "atlas": {"enabled": true}, "codex": {"enabled": false},
            }}},
        })
        .to_string(),
    )
    .unwrap();
    update(&ctx, mutation("remove", "atlas", Value::Null))
        .await
        .unwrap();
    update(&ctx, mutation("remove", "codex", Value::Null))
        .await
        .unwrap();
    let saved = stored(dir.path());
    let switches = &saved["projectSettingsOverrides"]["p1"]["providerInstances"];
    assert!(switches.get("atlas").is_none());
    assert_eq!(switches["codex"], json!({"enabled": false}));
}

#[tokio::test]
async fn a_mutation_needs_providers_manage_and_a_valid_operation() {
    let dir = tempfile::tempdir().unwrap();
    let body = mutation("create", "atlas", json!({"driver": "acpRegistry"}));
    let denied = update(&context(dir.path(), &["settings:write"]), body.clone())
        .await
        .unwrap_err();
    assert_eq!(denied["_tag"], "EnvironmentAuthorizationError");
    assert_eq!(denied["requiredPermission"], "providers:manage");
    let ctx = context(dir.path(), &MANAGE);
    for bad in [
        json!({"patch": {}, "providerInstanceMutation": {"type": "create", "instanceId": "a", "instance": {"driver": "x"}}}),
        mutation("rename", "atlas", Value::Null),
        mutation("create", "9bad", json!({"driver": "x"})),
        mutation("create", "atlas", json!({"driver": "x", "enabled": "yes"})),
        mutation("create", "atlas", Value::Null),
    ] {
        let error = update(&ctx, bad.clone()).await.unwrap_err();
        assert_eq!(error["_tag"], "RpcInvalidPayload", "{bad}");
    }
    assert!(!dir.path().join("settings.json").exists());
}
