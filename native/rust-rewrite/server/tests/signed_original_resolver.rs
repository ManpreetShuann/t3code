#![cfg(unix)]

// Opt-in test: this runs an unchanged pinned TypeScript runtime via local Node.
// It does not mount a default app, enable bearer auth, or launch a provider.
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
    response::Response,
};
use serde_json::{Value, json};
use t3_native_protocol::{
    AUTH_BROWSER_SESSION_PATH, Capabilities, EnvironmentDescriptor, Platform,
};
use t3_native_server::{
    acp_transport::{AcpTransport, Frame},
    auth::{BrowserAuth, routes},
    services::orch_engine::bound_acp_app_handoff::provision_generated_original_dispatch,
};
use tokio::{
    io::{AsyncWriteExt, BufReader, DuplexStream, duplex, split},
    net::TcpListener,
    process::Command,
    sync::oneshot,
    task::{LocalSet, spawn_local},
    time::timeout,
};
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires Node and an absolute checkout of the pinned original runtime with dependencies"]
async fn pinned_original_resolver_discovers_signed_rust_and_factory_reaches_ready() {
    let source = PathBuf::from(
        std::env::var_os("T3_PINNED_SIGNED_EFFECT_SOURCE")
            .expect("set T3_PINNED_SIGNED_EFFECT_SOURCE"),
    );
    assert!(source.is_absolute() && source.is_dir());
    timeout(
        Duration::from_secs(20),
        LocalSet::new().run_until(exercise(source)),
    )
    .await
    .expect("bounded signed discovery smoke");
}

async fn exercise(source: PathBuf) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let env_id = Uuid::new_v4();
    let environment = EnvironmentDescriptor {
        environment_id: env_id.to_string(),
        label: "Signed resolver smoke".to_owned(),
        platform: Platform::current(),
        server_version: "0-rust-preview".to_owned(),
        capabilities: Capabilities::default(),
        orchestration_protocol_version: Some(2),
    };
    let (wire, synthetic) = duplex(4096);
    let (eof, closed) = oneshot::channel();
    let peer = tokio::spawn(peer(synthetic, eof));
    let (owner, scope, task) = provision_generated_original_dispatch(address, wire, closed)
        .await
        .unwrap();
    let actor = spawn_local(task);
    let router = routes(
        BrowserAuth::new(address, env_id, Some(&nonce))
            .unwrap()
            .with_private_original_bound_dispatch_configured(owner, scope, environment.clone())
            .unwrap(),
    );

    // The test supervisor, not the pinned primary connection broker, mints
    // the one-use local RPC ticket. Only the intended Node child receives it.
    let auth = post(
        &router,
        address,
        AUTH_BROWSER_SESSION_PATH,
        None,
        Some(json!({"credential":nonce})),
    )
    .await;
    assert_eq!(auth.status(), StatusCode::OK);
    let cookie = auth.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let ticket = post(
        &router,
        address,
        "/api/auth/websocket-ticket",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(ticket.status(), StatusCode::OK);
    let ticket = to_bytes(ticket.into_body(), 4096).await.unwrap();
    let ticket: Value = serde_json::from_slice(&ticket).unwrap();
    let ticket = ticket["ticket"].as_str().expect("scoped RPC ticket");
    assert!(ticket.len() == 64 && ticket.bytes().all(|b| b.is_ascii_hexdigit()));
    let witness = serde_json::to_vec(&json!({
        "socketUrl":format!("ws://{address}/ws?wsTicket={ticket}"),
        "environment":environment,
    }))
    .expect("serialize synthetic ticket handoff");

    let (stop, stopping) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stopping.await;
            })
            .await
    });
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tools/verify-signed-original-resolver.mjs");
    let mut child = Command::new("node")
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").expect("PATH for local Node and git"),
        )
        .arg(script)
        .arg(source)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .expect("start original resolver smoke");
    let mut input = child.stdin.take().unwrap();
    input.write_all(&witness).await.expect("handoff via stdin");
    drop(input);
    let status = timeout(Duration::from_secs(13), child.wait())
        .await
        .expect("bounded pinned resolver and Effect readiness")
        .expect("join only Node child");
    assert!(
        status.success(),
        "original resolver and Effect socket did not reach readiness"
    );
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    // No message was sent, so this readiness-only test must not produce a transcript.
    assert!(actor.await.unwrap().is_err());
    peer.await.unwrap().unwrap();
    println!(
        "Pinned original resolver discovered the signed Rust environment and its Effect session reached ready."
    );
}

async fn post(
    router: &Router,
    address: SocketAddr,
    path: &str,
    cookie: Option<&str>,
    json: Option<Value>,
) -> Response {
    let mut request = Request::post(path)
        .header(header::HOST, address.to_string())
        .header(header::ORIGIN, format!("http://{address}"));
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let body = if let Some(json) = json {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(json.to_string())
    } else {
        Body::empty()
    };
    router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn peer(stream: DuplexStream, eof: oneshot::Sender<()>) -> io::Result<()> {
    let (reader, writer) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(reader), writer);
    for (expected, result) in [
        (
            "initialize",
            json!({"protocolVersion":2,"info":{"name":"resolver-smoke","version":"1"}}),
        ),
        (
            "session/new",
            json!({"sessionId":"resolver-smoke-session","configOptions":[{
                "configId":"model","name":"Fixture model","category":"model","type":"select",
                "currentValue":"inert-dormant-model","options":[{"value":"inert-dormant-model","name":"Fixture model"}]
            }]}),
        ),
    ] {
        let Some(Frame::Request {
            id,
            method,
            params: Some(_),
        }) = peer.read_frame().await.unwrap()
        else {
            panic!("expected generated ACP startup request");
        };
        assert_eq!(method, expected);
        peer.write_frame(&Frame::Success { id, result })
            .await
            .unwrap();
    }
    assert!(
        peer.read_frame().await.unwrap().is_none(),
        "discovery cannot send a prompt"
    );
    eof.send(())
        .map_err(|()| io::Error::other("actor did not await trusted EOF"))
}
