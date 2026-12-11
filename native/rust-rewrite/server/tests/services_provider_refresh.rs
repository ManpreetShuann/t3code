//! `server.refreshProviders` on the services lane: the snapshots
//! `provider_snapshots` lists, shaped by the original handler's flags.

use serde_json::{Value, json};
use t3_native_server::services::{Dispatch, ServiceContext, route};

fn context(state_dir: &std::path::Path, scopes: &[&str]) -> ServiceContext {
    ServiceContext {
        state_dir: state_dir.to_path_buf(),
        workspace_root: state_dir.to_path_buf(),
        granted_scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
    }
}

async fn call(ctx: &ServiceContext, payload: Value) -> Dispatch {
    route(ctx, "viewer", "server.refreshProviders", &payload)
        .await
        .expect("the services lane answers server.refreshProviders")
}

async fn providers(ctx: &ServiceContext, payload: Value) -> Vec<Value> {
    match call(ctx, payload).await {
        Dispatch::Success(value) => value["providers"].as_array().unwrap().clone(),
        _ => panic!("expected success"),
    }
}

fn state_with_instances() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("settings.json"),
        json!({"providerInstances": {
            "atlas": {"driver": "acpRegistry", "displayName": "Atlas", "config": {"agentId": "atlas"}},
            "beacon": {"driver": "acpRegistry", "config": {"agentId": "beacon"}},
        }})
        .to_string(),
    )
    .unwrap();
    dir
}

#[tokio::test]
async fn a_refresh_answers_the_listed_snapshots() {
    let dir = state_with_instances();
    let ctx = context(dir.path(), &["orchestration:read"]);
    let all = providers(&ctx, json!({})).await;
    let ids: Vec<&str> = all
        .iter()
        .map(|row| row["instanceId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["beacon", "atlas"]); // an unnamed row sorts first
    assert_eq!(
        all[0]["message"],
        "Checking ACP Registry agent readiness..."
    );
}

#[tokio::test]
async fn the_flags_choose_what_the_reply_carries() {
    let dir = state_with_instances();
    let ctx = context(dir.path(), &["orchestration:read"]);
    for payload in [
        json!({"modelCatalogOnly": true}),
        json!({"limitsOnly": true}),
        json!({"omitProviders": true}),
        json!({"omitProviders": true, "instanceId": "atlas"}),
    ] {
        assert!(
            providers(&ctx, payload.clone()).await.is_empty(),
            "{payload}"
        );
    }
    let scoped = providers(
        &ctx,
        json!({"instanceId": "atlas", "cwd": "/work", "workspaceSnapshotsOnDemand": true}),
    )
    .await;
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0]["instanceId"], "atlas");
    assert_eq!(scoped[0]["models"], json!([]));
    assert_eq!(
        providers(&ctx, json!({"instanceId": "atlas", "cwd": "/work"}))
            .await
            .len(),
        2
    );
}

#[tokio::test]
async fn scope_and_payload_are_checked() {
    let dir = state_with_instances();
    let denied = call(&context(dir.path(), &[]), json!({})).await;
    let Dispatch::Failure(error) = denied else {
        panic!("expected failure")
    };
    assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
    let ctx = context(dir.path(), &["orchestration:read"]);
    for payload in [json!({"fresh": "yes"}), json!({"cwd": " "}), json!([])] {
        let Dispatch::Failure(error) = call(&ctx, payload.clone()).await else {
            panic!("expected failure for {payload}")
        };
        assert_eq!(error["_tag"], "RpcInvalidPayload", "{payload}");
    }
}
