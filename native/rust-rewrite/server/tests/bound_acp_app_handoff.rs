//! Provisioning over a synthetic in-memory V2 peer. No listener or process.

#![cfg(unix)]

use std::time::Duration;

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use t3_native_server::{
    acp_transport::{AcpTransport, Frame},
    services::orch_engine::{
        bound_acp_app_handoff::{BoundAcpAppHost, provision_bound_acp_app},
        ids::ProviderInstanceId,
    },
};
use tokio::{
    io::{BufReader, duplex, split},
    task::{LocalSet, spawn_local},
    time::timeout,
};
use tower::ServiceExt;

const BIND: &str = "127.0.0.1:49243";
const MODEL: &str = "fixture-match";

#[tokio::test]
async fn scratch_handoff_issues_only_the_verified_peers_private_capability() {
    timeout(
        Duration::from_secs(8),
        LocalSet::new().run_until(async {
            for matches in [true, false] {
                let (port, peer) = duplex(4096);
                let synthetic = tokio::spawn(async move {
                    let (read, write) = split(peer);
                    let mut peer = AcpTransport::new(BufReader::new(read), write);
                    for (expected, result) in [
                        (
                            "initialize",
                            json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}}),
                        ),
                        (
                            "session/new",
                            json!({
                                "sessionId":"handoff-test-peer",
                                "configOptions":[{
                                    "configId":"model","name":"Fixture model","category":"model",
                                    "type":"select","currentValue":MODEL,
                                    "options":[{"value":MODEL,"name":"Fixture model"}]
                                }]
                            }),
                        ),
                    ] {
                        let Some(Frame::Request {
                            id,
                            method,
                            params: Some(params),
                        }) = peer.read_frame().await.unwrap()
                        else {
                            panic!("missing synthetic startup request");
                        };
                        assert_eq!(method, expected);
                        if expected == "initialize" {
                            assert_eq!(params["protocolVersion"], 2);
                        } else {
                            let cwd = std::path::Path::new(params["cwd"].as_str().unwrap());
                            assert!(cwd.is_absolute());
                            assert!(cwd.read_dir().unwrap().next().is_none());
                            assert_eq!(params["mcpServers"], json!([]));
                        }
                        peer.write_frame(&Frame::Success { id, result })
                            .await
                            .unwrap();
                    }
                    assert!(
                        peer.read_frame().await.unwrap().is_none(),
                        "unexpected post-startup ACP request"
                    );
                });
                let mut issued = None;
                let result = provision_bound_acp_app(
                    BoundAcpAppHost {
                        bind: BIND.parse().unwrap(),
                        instance: ProviderInstanceId::new("handoff-fixture"),
                        model: if matches { MODEL } else { "fixture-mismatch" }.to_owned(),
                    },
                    port,
                    |access| {
                        assert!(issued.replace(access).is_none());
                        Ok(())
                    },
                )
                .await;
                if matches {
                    let (router, actor) = result.expect("matching model must provision");
                    let access = issued.expect("authorized caller receives the capability");
                    assert_eq!(access.origin, format!("http://{BIND}"));
                    assert_ne!(access.project.as_str(), access.thread.as_str());
                    assert_ne!(access.thread.as_str(), access.command.as_str());
                    assert!(access.authorization().is_sensitive());
                    let secret = access
                        .authorization()
                        .to_str()
                        .unwrap()
                        .strip_prefix("Bearer ")
                        .unwrap();
                    assert!(secret.len() == 64 && secret.bytes().all(|b| b.is_ascii_hexdigit()));
                    let actor = spawn_local(actor);
                    let request = || {
                        Request::builder()
                            .uri(format!("/bound-acp/{}/status", access.command))
                            .header(header::HOST, BIND)
                            .header(header::ORIGIN, access.origin.as_str())
                    };
                    let anonymous = router
                        .clone()
                        .oneshot(request().body(Body::empty()).unwrap())
                        .await
                        .unwrap();
                    assert_eq!(anonymous.status(), StatusCode::FORBIDDEN);
                    let disabled_original = router
                        .clone()
                        .oneshot(
                            Request::builder()
                                .uri("/api/projects")
                                .header(header::HOST, BIND)
                                .header(header::ORIGIN, access.origin.as_str())
                                .header(header::AUTHORIZATION, access.authorization().clone())
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(disabled_original.status(), StatusCode::NOT_FOUND);
                    let valid = router
                        .oneshot(
                            request()
                                .header(header::AUTHORIZATION, access.authorization().clone())
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(valid.status(), StatusCode::OK);
                    assert_eq!(valid.headers()[header::CACHE_CONTROL], "no-store");
                    let body = to_bytes(valid.into_body(), 4096).await.unwrap();
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(body["phase"], "unknown");
                    actor.await.unwrap();
                } else {
                    assert!(result.is_err(), "mismatched advertised model admitted");
                    assert!(
                        issued.is_none(),
                        "capability issued for the mismatched peer"
                    );
                }
                synthetic.await.unwrap();
            }
        }),
    )
    .await
    .expect("scratch handoff test exceeded its deadline");
}
