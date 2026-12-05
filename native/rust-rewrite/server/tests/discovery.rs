use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use serde_json::json;
use t3_native_protocol::{Capabilities, ENVIRONMENT_PATH, EnvironmentDescriptor, Platform};
use t3_native_server::{AppState, load_or_create_identity, router};
use tower::ServiceExt;

async fn get(path: &str, secret: Option<&str>) -> Response {
    router(AppState {
        descriptor: EnvironmentDescriptor {
            environment_id: "test-environment".into(),
            label: "Rust development".into(),
            platform: Platform {
                os: "linux".into(),
                arch: "x64".into(),
            },
            server_version: "0.1.0-rust-preview".into(),
            capabilities: Capabilities::default(),
            orchestration_protocol_version: None,
        },
        readiness_secret: secret.map(Into::into),
    })
    .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
    .await
    .unwrap()
}

#[tokio::test]
async fn exposes_descriptor_without_claiming_unported_protocol() {
    let response = get(ENVIRONMENT_PATH, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        value,
        json!({
            "environmentId": "test-environment",
            "label": "Rust development",
            "platform": {"os": "linux", "arch": "x64"},
            "serverVersion": "0.1.0-rust-preview",
            "capabilities": {"repositoryIdentity": false}
        })
    );
    assert_eq!(get("/ws", None).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn readiness_proof_matches_existing_wire_algorithm() {
    let response = get(
        "/.well-known/t3/desktop-readiness?challenge=a%2Bb",
        Some("test-key"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = to_bytes(response.into_body(), 64).await.unwrap();
    assert_eq!(
        body.as_ref(),
        b"6cb77e2314432dc5e0b39c8814c427a56ee2a6e029c73641ed1c699e3408e17a",
    );
}

#[tokio::test]
async fn readiness_is_not_available_without_both_key_and_bounded_challenge() {
    let root = "/.well-known/t3/desktop-readiness";
    assert_eq!(
        get(&format!("{root}?challenge=abc"), None).await.status(),
        StatusCode::NOT_FOUND
    );
    for suffix in [
        "".into(),
        "?challenge=".into(),
        format!("?challenge={}", "a".repeat(129)),
    ] {
        assert_eq!(
            get(&format!("{root}{suffix}"), Some("test-key"))
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }
}

#[test]
fn persists_one_identity_across_concurrent_starts_and_preserves_bad_state() {
    let state = tempfile::tempdir().unwrap();
    let ids = std::thread::scope(|scope| {
        (0..8)
            .map(|_| scope.spawn(|| load_or_create_identity(state.path()).unwrap()))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(ids.iter().all(|id| *id == ids[0]));
    assert_eq!(load_or_create_identity(state.path()).unwrap(), ids[0]);
    let identity_path = state.path().join("environment-id");
    std::fs::write(&identity_path, "invalid").unwrap();
    assert!(load_or_create_identity(state.path()).is_err());
    assert_eq!(std::fs::read_to_string(identity_path).unwrap(), "invalid");
}
