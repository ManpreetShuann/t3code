//! Real one-use browser ticket and signed original dispatch socket, confined
//! to an ephemeral event store and one synthetic in-process ACP peer.
use std::{net::SocketAddr, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, Response, StatusCode, header},
};
use serde_json::{Value, json};
use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex, split},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::{LocalSet, spawn_local},
    time::timeout,
};
use tower::ServiceExt;
use uuid::Uuid;

use super::{BrowserAuth, routes};
use crate::{
    acp_transport::{AcpTransport, Frame},
    services::orch_engine::bound_acp_app_handoff::provision_generated_original_dispatch,
};

const TICKET: &str = "/api/auth/websocket-ticket/rpc";
const HTTP_LIMIT: u64 = 16 * 1024;
const MODEL: &str = "inert-dormant-model";
const NATIVE_SESSION: &str = "signed-original-dispatch-peer";
const PROMPT: &str = "Send on the signed original socket.";
const REPLY: &str = "This reply belongs to the signed original command.";

#[tokio::test]
async fn private_signed_original_dispatch_accepts_one_exact_command_and_reopens_after_eof() {
    timeout(
        Duration::from_secs(12),
        LocalSet::new().run_until(exercise()),
    )
    .await
    .expect("bounded signed original dispatch");
}

#[tokio::test]
async fn signed_client_thread_create_persists_and_reads_the_same_catalog() {
    timeout(Duration::from_secs(8), LocalSet::new().run_until(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let origin = format!("http://{address}");
        let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let (auth, supervisor, task) = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce))
            .unwrap().with_private_client_thread_create().unwrap();
        let scope = supervisor.scope().clone();
        let actor = spawn_local(task.run());
        let router = routes(auth);
        let cookie = sign_in(&router, address, &origin, &nonce).await;
        let snapshot = |authenticated| {
            let mut request = Request::get("/api/orchestration/shell")
                .header(header::HOST, address.to_string())
                .header(header::ORIGIN, &origin)
                .header("x-t3-orchestration-protocol", "2");
            if authenticated { request = request.header(header::COOKIE, &cookie); }
            router.clone().oneshot(request.body(Body::empty()).unwrap())
        };
        assert_eq!(snapshot(false).await.unwrap().status(), StatusCode::UNAUTHORIZED);
        let read = |response: Response<Body>| async move {
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 128 * 1024).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        let before = read(snapshot(true).await.unwrap()).await;
        assert_eq!(before["threads"], json!([]));
        let ticket = mint(&router, address, &origin, &cookie).await;
        let (shutdown, server) = serve(listener, router.clone());
        let (status, mut socket) = upgrade(address, &origin, Some(&ticket), None).await;
        assert_eq!(status, 101);
        let create = |id| json!({"_tag":"Request","tag":"orchestration.dispatchCommand","id":id,"headers":[],
            "payload":{"type":"thread.create","projectId":scope.project,"threadId":scope.thread,
                "commandId":scope.command,"title":"Created through signed client","createdBy":"user",
                "creationSource":"web","runtimeMode":"approval-required","interactionMode":"default",
                "branch":null,"worktreePath":null,"modelSelection":{"instanceId":scope.instance,"model":scope.model}}});
        send_json(&mut socket, create("created")).await;
        let frame = frame_json(&mut socket).await;
        let sequence = frame["exit"]["value"]["sequence"].as_u64().expect("actual creation receipt");
        assert_eq!(frame, ack("created", sequence));
        assert!(sequence > before["snapshotSequence"].as_u64().unwrap());
        send_json(&mut socket, create("replay")).await;
        assert_eq!(frame_json(&mut socket).await, ack("replay", sequence));
        let after = read(snapshot(true).await.unwrap()).await;
        assert_eq!(after["snapshotSequence"], sequence);
        let [thread] = after["threads"].as_array().unwrap().as_slice() else { panic!("one owned thread") };
        assert_eq!(thread["id"], scope.thread.as_str());
        assert_eq!(thread["projectId"], scope.project.as_str());
        let (owner, receipt) = supervisor
            .handoff(std::time::Instant::now() + Duration::from_secs(2)).await
            .expect("one trusted in-process handoff after the signed Create")
            .into_parts();
        assert_eq!(receipt, sequence);
        assert_eq!(owner.thread(), &scope.thread);
        assert_eq!(owner.project(), &scope.project);
        drop(owner);
        drop(socket);
        drop(router);
        shutdown.send(()).unwrap();
        server.await.unwrap().unwrap();
        actor.await.unwrap();
    })).await.expect("bounded signed client create");
}

#[tokio::test]
async fn signed_first_message_launch_prepares_and_reopens_on_real_loopback() {
    use std::{
        sync::{Arc, OnceLock},
        time::Instant,
    };

    use crate::services::orch_engine::client_thread_create_intake::first_message_fixture_intake::FirstMessageFixture;

    timeout(
        Duration::from_secs(14),
        LocalSet::new().run_until(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let origin = format!("http://{address}");
            let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let mut auth = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce)).unwrap();
            auth.require_fresh_event_shell().unwrap();
            let shared = auth.shared.clone();
            let pinned = Arc::new(OnceLock::<(Uuid, Instant)>::new());
            let active_pin = pinned.clone();
            let (fixture, supervisor, task) = FirstMessageFixture::new(
                Instant::now() + Duration::from_secs(7),
                Arc::new(move || {
                    // Construction precedes browser bootstrap. No dispatcher is
                    // reachable before the exact session is bound below.
                    shared.state.lock().is_ok_and(|state| match active_pin.get() {
                        Some((id, deadline)) => state.session.as_ref().is_some_and(|session| {
                            session.id == *id
                                && session.deadline == *deadline
                                && *deadline > Instant::now()
                        }),
                        None => state.session.is_none(),
                    })
                }),
            )
            .unwrap();
            let scope = fixture.scope().clone();
            auth.project_rpc_event_shell =
                Some(Arc::new(super::EventShellLane::FirstMessageFixture(Box::new(fixture))));
            let shared = auth.shared.clone();
            let router = routes(auth);
            let cookie = sign_in(&router, address, &origin, &nonce).await;
            {
                let state = shared.state.lock().unwrap();
                let session = state.session.as_ref().unwrap();
                pinned.set((session.id, session.deadline)).unwrap();
            }
            let ticket = mint(&router, address, &origin, &cookie).await;
            let task = spawn_local(task.run());
            let (shutdown, server) = serve(listener, router);
            assert_eq!(upgrade(address, &origin, None, Some(&cookie)).await.0, 400);
            assert_eq!(
                upgrade(address, "http://invalid.example", Some(&ticket), None)
                    .await
                    .0,
                403
            );
            let (status, mut socket) = upgrade(address, &origin, Some(&ticket), None).await;
            assert_eq!(status, 101);
            let reused = upgrade(address, &origin, Some(&ticket), None).await.0;
            assert!(matches!(reused, 401 | 403));

            let message = Uuid::new_v4().to_string();
            let text = "  Save this first prompt.\nPreserve the spacing.  ";
            let original = json!({
                "_tag":"Request", "id":"launch", "tag":"orchestration.launchThread", "headers":[],
                "payload":{
                    "commandId":scope.launch_command, "threadId":scope.thread, "projectId":scope.project,
                    "title":"First signed launch", "creationSource":"web",
                    "runtimeMode":"approval-required", "interactionMode":"default",
                    "modelSelection":{"instanceId":scope.instance,"model":scope.model},
                    "workspaceStrategy":{"type":"root"},
                    "initialMessage":{"messageId":message,"text":text,"attachments":[]}
                }
            });
            send_json(&mut socket, original.clone()).await;
            let first = frame_json(&mut socket).await;
            assert_eq!(first["requestId"], "launch");
            assert_eq!(first["exit"]["_tag"], "Success");
            let initial = &first["exit"]["value"];
            assert_eq!(initial["resumed"], false);
            assert_eq!(initial["threadId"], scope.thread.as_str());
            assert_eq!(initial["projection"]["runs"][0]["status"], "preparing");
            assert_eq!(initial["projection"]["messages"][0]["text"], text);
            assert_eq!(initial["projection"]["providerSessions"], json!([]));

            let mut retry = original;
            retry["id"] = json!("retry");
            send_json(&mut socket, retry.clone()).await;
            let retry_reply = frame_json(&mut socket).await;
            let mut expected = initial.clone();
            expected["resumed"] = json!(true);
            assert_eq!(retry_reply["requestId"], "retry");
            assert_eq!(retry_reply["exit"]["value"], expected);
            retry["id"] = json!("changed");
            retry["payload"]["initialMessage"]["text"] = json!("A different first prompt.");
            send_json(&mut socket, retry).await;
            assert_eq!(
                frame_json(&mut socket).await["exit"]["cause"][0]["error"]["_tag"],
                "OrchestrationV2ThreadLaunchError"
            );
            let handoff = supervisor.handoff().await.unwrap();
            drop(socket);
            shutdown.send(()).unwrap();
            server.await.unwrap().unwrap();
            task.await.unwrap();

            // Only the trusted, consuming handoff survives server shutdown.
            // Reuse that exact original ledger for one synthetic ACP response.
            handoff
                .assert_signed_launch_completed_after_reopen(&scope, initial, &message, text)
                .await;
        }),
    )
    .await
    .expect("bounded authenticated first-message launch");
}

#[tokio::test]
async fn phased_original_project_delete_replays_exact_tombstone_after_denied_activation() {
    timeout(
        Duration::from_secs(12),
        LocalSet::new().run_until(exercise_phased_project_delete()),
    )
    .await
    .expect("bounded original project delete");
}

async fn exercise_phased_project_delete() {
    use super::phased_bound_reads::wire_test::get;
    use super::phased_project_reads::wire_test::assert_snapshot;

    const PROJECTS: &str = "/api/projects";
    const SHELL: &str = "/api/orchestration/shell";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let environment = Uuid::new_v4();
    let (auth, supervisor, create_task) = BrowserAuth::new(address, environment, Some(&nonce))
        .unwrap()
        .with_private_discoverable_phased_client_thread_create(environment)
        .unwrap();
    let scope = supervisor.scope().clone();
    let actor = spawn_local(create_task.run());
    let router = routes(auth);
    let (shutdown, server) = serve(listener, router.clone());
    let cookie = sign_in(&router, address, &origin, &nonce).await;
    let project = assert_snapshot(&router, address, &cookie, scope.project.as_str()).await;
    let (status, bytes) = get(address, SHELL, Some(&cookie), false).await;
    assert_eq!(status, 200);
    let before: Value = serde_json::from_slice(&bytes).unwrap();
    let prior_sequence = before["snapshotSequence"].as_u64().unwrap();
    assert_eq!(before["threads"], json!([]));

    let command_id = Uuid::new_v4().to_string();
    let delete = json!({
        "type": "project.delete", "projectId": scope.project, "commandId": command_id,
    });
    assert_eq!(
        mutate_project_http(address, &origin, None, &delete).await.0,
        401
    );
    assert_eq!(
        mutate_project_http(address, "http://foreign.invalid", Some(&cookie), &delete)
            .await
            .0,
        403
    );
    let mut foreign = delete.clone();
    foreign["projectId"] = json!(Uuid::new_v4().to_string());
    assert_eq!(
        mutate_project_http(address, &origin, Some(&cookie), &foreign)
            .await
            .0,
        400
    );

    let (status, tombstone) = mutate_project_http(address, &origin, Some(&cookie), &delete).await;
    assert_eq!(status, 200);
    let deleted: Value = serde_json::from_slice(&tombstone).unwrap();
    let date = deleted["deletedAt"].as_str().unwrap();
    assert!(date.parse::<jiff::Timestamp>().is_ok());
    let mut expected = project;
    expected["repositoryIdentity"] = Value::Null;
    expected["faviconPath"] = Value::Null;
    expected["projectIcon"] = Value::Null;
    expected["deletedAt"] = json!(date);
    expected["updatedAt"] = json!(date);
    assert_eq!(deleted, expected);
    assert_eq!(
        mutate_project_http(address, &origin, Some(&cookie), &delete).await,
        (200, tombstone.clone())
    );

    // With no accepted thread the exact durable owner must remain on the
    // authoring phase; activation must not exchange bytes with the inert peer.
    let (stream, mut inert_peer) = duplex(4096);
    let (_eof, closed) = oneshot::channel();
    assert!(
        timeout(
            Duration::from_secs(2),
            supervisor.activate(stream, closed, false)
        )
        .await
        .expect("refuse activation before starting provider")
        .is_err()
    );
    let mut peer_bytes = Vec::new();
    inert_peer.read_to_end(&mut peer_bytes).await.unwrap();
    assert!(peer_bytes.is_empty());
    assert_eq!(
        mutate_project_http(address, &origin, Some(&cookie), &delete).await,
        (200, tombstone)
    );
    let mut new_command = delete;
    new_command["commandId"] = json!(Uuid::new_v4().to_string());
    assert_eq!(
        mutate_project_http(address, &origin, Some(&cookie), &new_command)
            .await
            .0,
        400
    );

    let (status, bytes) = get(address, PROJECTS, Some(&cookie), false).await;
    assert_eq!(status, 200);
    let projects: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(projects["projects"], json!([]));
    let (status, bytes) = get(address, SHELL, Some(&cookie), false).await;
    assert_eq!(status, 200);
    let shell: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(shell["snapshotSequence"], prior_sequence + 1);
    assert_eq!(shell["projects"], json!([]));
    assert_eq!(shell["threads"], json!([]));

    drop(router);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    actor.await.unwrap();
}

async fn mutate_project_http(
    address: SocketAddr,
    origin: &str,
    cookie: Option<&str>,
    payload: &Value,
) -> (u16, Vec<u8>) {
    let cookie = cookie.map_or_else(String::new, |cookie| format!("Cookie: {cookie}\r\n"));
    let payload = payload.to_string();
    let mut socket = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /api/projects/mutate HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{cookie}\r\n{payload}",
        payload.len(),
    );
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut wire = Vec::new();
    socket
        .take(HTTP_LIMIT)
        .read_to_end(&mut wire)
        .await
        .unwrap();
    let body = wire
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .unwrap()
        + 4;
    let headers = std::str::from_utf8(&wire[..body]).unwrap();
    let status = headers
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("cache-control: private, no-store"))
    );
    (status, wire[body..].to_vec())
}

#[tokio::test]
async fn phased_signed_dispatch_creates_then_sends_on_one_listener_after_reconnect() {
    timeout(
        Duration::from_secs(12),
        LocalSet::new().run_until(exercise_phased(false)),
    )
    .await
    .expect("bounded signed Create and reconnect-to-Send");
}

#[tokio::test]
async fn phased_project_rename_precedes_signed_create_send_and_reopen() {
    timeout(
        Duration::from_secs(12),
        LocalSet::new().run_until(exercise_phased(true)),
    )
    .await
    .expect("bounded rename, signed reconnect, Send and same-store reopen");
}

const RENAMED_PROJECT: &str = "Renamed on the authenticated Rust server";

async fn exercise_phased(rename: bool) {
    use super::phased_bound_reads::wire_test as phase_reads;
    use super::phased_project_reads::wire_test as project_reads;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let environment = Uuid::new_v4();
    let (auth, supervisor, create_task) = BrowserAuth::new(address, environment, Some(&nonce))
        .unwrap()
        .with_private_discoverable_phased_client_thread_create(environment)
        .unwrap();
    let create_scope = supervisor.scope().clone();
    let create_actor = spawn_local(create_task.run());
    let router = routes(auth);
    // Prove that an admitted prebuilt bundle and the same phased RPC owner
    // actually share this TCP listener, without executing any browser code.
    #[cfg(target_os = "linux")]
    let (_renderer, router) = attach_phased_renderer_fixture(router, address);
    let (shutdown, server) = serve(listener, router.clone());
    #[cfg(target_os = "linux")]
    assert_phased_renderer_assets(address).await;
    let cookie = sign_in(&router, address, &origin, &nonce).await;
    let ticket = mint(&router, address, &origin, &cookie).await;
    let spare = mint(&router, address, &origin, &cookie).await;
    let (status, mut old_socket) = upgrade(address, &origin, Some(&ticket), None).await;
    assert_eq!(status, 101);
    let project = project_reads::assert_snapshot(&router, address, &cookie, create_scope.project.as_str()).await;
    let project = if rename {
        let renamed = rename_project_over_http(address, &origin, &cookie, &project, &mut old_socket).await;
        let snapshot = project_reads::assert_snapshot(
            &router,
            address,
            &cookie,
            create_scope.project.as_str(),
        )
        .await;
        assert_eq!(snapshot["title"], renamed["title"]);
        assert_eq!(snapshot["updatedAt"], renamed["updatedAt"]);
        snapshot
    } else {
        project
    };
    let create_config = confirm_config_subscription(&mut old_socket, "before-create").await;
    assert_actual_lifecycle_welcome(&mut old_socket, "lifecycle-before", &create_config, &project)
        .await;
    assert_eq!(create_config["environment"]["environmentId"], environment.to_string());
    assert!(create_config["cwd"].as_str().unwrap().ends_with("/workspace"));
    let shell_cursor = if rename {
        None
    } else {
        subscribe_create_shell(&mut old_socket, "shell-live", json!({
            "requestCompletionMarker": true,
            "knownProjectIdentities": "test-original-http-preload"
        })).await;
        let initial = frame_json(&mut old_socket).await;
        assert_eq!(initial["requestId"], "shell-live");
        assert_eq!(initial["values"][0]["kind"], "snapshot");
        assert_eq!(initial["values"][0]["snapshot"]["projects"][0]["id"], project["id"]);
        assert_eq!(initial["values"][1], json!({"kind":"synchronized"}));
        // Wrong ACK deliberately leaves the snapshot outstanding across the mutation.
        send_json(&mut old_socket, json!({"_tag":"Ack","requestId":"unrelated-shell"})).await;
        Some(initial["values"][0]["snapshot"]["snapshotSequence"].as_u64().expect("snapshot cursor"))
    };
    send_json(&mut old_socket, json!({
        "_tag":"Request","tag":"orchestration.dispatchCommand","id":"create","headers":[],
        "payload":{"type":"thread.create","projectId":create_scope.project,"threadId":create_scope.thread,
            "commandId":create_scope.command,"title":"Created before signed reconnect","createdBy":"user",
            "creationSource":"web","runtimeMode":"approval-required","interactionMode":"default",
            "branch":null,"worktreePath":null,"modelSelection":{"instanceId":create_scope.instance,"model":create_scope.model}}
    })).await;
    let created = timeout(Duration::from_secs(2), frame_json(&mut old_socket))
        .await.expect("Create reply");
    let create_sequence = created["exit"]["value"]["sequence"].as_u64().unwrap();
    assert_eq!(created, ack("create", create_sequence));
    if let Some(cursor) = shell_cursor {
        assert!(timeout(Duration::from_millis(150), frame_json(&mut old_socket)).await.is_err());
        send_json(&mut old_socket, json!({"_tag":"Ack","requestId":"shell-live"})).await;
        let live = frame_json(&mut old_socket).await;
        assert_eq!(live["requestId"], "shell-live");
        let delta = &live["values"][0];
        assert_eq!(delta["kind"], "thread.updated");
        assert_eq!(delta["sequence"], create_sequence);
        assert_eq!(delta["thread"]["id"], create_scope.thread.as_str());
        send_json(&mut old_socket, json!({
            "_tag":"Interrupt","requestId":"shell-live","interruptors":[]
        })).await;
        let interrupted = frame_json(&mut old_socket).await;
        assert_eq!(interrupted["requestId"], "shell-live");
        assert_eq!(interrupted["exit"]["cause"][0]["_tag"], "Interrupt");

        subscribe_create_shell(&mut old_socket, "shell-replay", json!({
            "afterSequence": cursor, "requestCompletionMarker": true, "httpSnapshotFallback": true
        })).await;
        let replay = frame_json(&mut old_socket).await;
        assert_eq!(replay["requestId"], "shell-replay");
        assert_eq!(replay["values"], json!([delta, {"kind":"synchronized"}]));
        send_json(&mut old_socket, json!({
            "_tag":"Interrupt","requestId":"shell-replay","interruptors":[]
        })).await;
        assert_eq!(frame_json(&mut old_socket).await["requestId"], "shell-replay");

        subscribe_create_shell(&mut old_socket, "shell-fallback", json!({
            "afterSequence": create_sequence + 1, "requestCompletionMarker": true, "httpSnapshotFallback": true
        })).await;
        let fallback = frame_json(&mut old_socket).await;
        assert_eq!(fallback["requestId"], "shell-fallback");
        assert_eq!(fallback["values"], json!([{"kind":"snapshot-required"}]));
        send_json(&mut old_socket, json!({"_tag":"Ack","requestId":"shell-fallback"})).await;
        let exited = frame_json(&mut old_socket).await;
        assert_eq!(exited["requestId"], "shell-fallback");
        assert_eq!(exited["exit"]["_tag"], "Success");
    }

    assert_original_labels(&mut old_socket, create_scope.thread.as_str(), create_scope.project.as_str()).await;
    phase_reads::before_activation(address, &cookie, create_scope.thread.as_str()).await;

    let (stream, synthetic) = duplex(4096);
    let (finish, hold) = oneshot::channel();
    let (eof, closed) = oneshot::channel();
    let peer = tokio::spawn(run_peer(synthetic, hold, eof));
    let (bound, reopen_task) = timeout(Duration::from_secs(3), supervisor.activate(stream, closed, false))
        .await.expect("activate exact created owner").unwrap();
    let reopen_actor = spawn_local(reopen_task);
    assert_eq!(bound.bind(), address);
    assert_eq!(bound.project(), &create_scope.project);
    assert_eq!(bound.thread(), &create_scope.thread);
    let thread = bound.thread().as_str();
    phase_reads::before_reply(address, &cookie, thread).await;
    let shell_path = "/api/orchestration/shell";
    let (status, startup_shell) = phase_reads::get(address, shell_path, Some(&cookie), false).await;
    assert_eq!(status, 200);
    let startup_shell: Value = serde_json::from_slice(&startup_shell).unwrap();
    assert_eq!(startup_shell["snapshotSequence"], create_sequence);
    assert_eq!(startup_shell["threads"][0]["id"], thread);
    if rename {
        assert_eq!(startup_shell["projects"][0]["id"], project["id"]);
        assert_eq!(startup_shell["projects"][0]["title"], RENAMED_PROJECT);
        assert_eq!(startup_shell["projects"][0]["hasCustomTitle"], true);
    }
    for (origins, sites, authenticated, protocol, expected) in [
        (&[][..], &["same-origin"][..], true, "2", StatusCode::OK),
        (&[][..], &[][..], true, "2", StatusCode::FORBIDDEN),
        (
            &[][..],
            &["cross-site"][..],
            true,
            "2",
            StatusCode::FORBIDDEN,
        ),
        (
            &[][..],
            &["same-origin", "same-origin"][..],
            true,
            "2",
            StatusCode::FORBIDDEN,
        ),
        (
            &["https://foreign.invalid"][..],
            &["same-origin"][..],
            true,
            "2",
            StatusCode::FORBIDDEN,
        ),
        (
            &[origin.as_str(), origin.as_str()][..],
            &["same-origin"][..],
            true,
            "2",
            StatusCode::FORBIDDEN,
        ),
        (
            &[][..],
            &["same-origin"][..],
            false,
            "2",
            StatusCode::UNAUTHORIZED,
        ),
        (
            &[][..],
            &["same-origin"][..],
            true,
            "1",
            StatusCode::UPGRADE_REQUIRED,
        ),
    ] {
        let mut request = Request::get(shell_path)
            .header(header::HOST, address.to_string())
            .header("x-t3-orchestration-protocol", protocol);
        for origin in origins {
            request = request.header(header::ORIGIN, *origin);
        }
        for site in sites {
            request = request.header("sec-fetch-site", *site);
        }
        if authenticated {
            request = request.header(header::COOKIE, &cookie);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let bytes = axum::body::to_bytes(response.into_body(), HTTP_LIMIT as usize)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                startup_shell
            );
        }
    }
    assert_eq!(project_reads::assert_snapshot(&router, address, &cookie, create_scope.project.as_str()).await, project);
    let command = bound.command().as_str();
    let message = Uuid::new_v4().to_string();
    let exact = |id| dispatch(id, thread, command, &message, PROMPT);

    let (stale, _) = timeout(Duration::from_secs(2), upgrade(address, &origin, Some(&spare), None))
        .await.expect("stale ticket denial");
    assert!(matches!(stale, 401 | 403));
    // The same authenticated TCP socket that succeeded at Create is not
    // silently upgraded to the next lane, even with a valid Send payload.
    send_json(&mut old_socket, exact("stale-send")).await;
    let mut closed = [0_u8; 1];
    assert_eq!(timeout(Duration::from_secs(2), old_socket.read(&mut closed))
        .await.expect("stale Create connection closed").unwrap(), 0);
    drop(old_socket);

    let fresh = mint(&router, address, &origin, &cookie).await;
    let (status, mut socket) = upgrade(address, &origin, Some(&fresh), None).await;
    assert_eq!(status, 101);
    let bound_config = confirm_config_subscription(&mut socket, "after-reconnect").await;
    assert_eq!(create_config, bound_config);
    assert_actual_lifecycle_welcome(&mut socket, "lifecycle-bound", &bound_config, &project).await;
    let (reused, _) = upgrade(address, &origin, Some(&fresh), None).await;
    assert!(matches!(reused, 401 | 403));
    assert_original_labels(&mut socket, thread, create_scope.project.as_str()).await;
    // A Send on another authenticated socket must wake a quiet sidebar.
    let mut sidebar = if rename {
        None
    } else {
        let ticket = mint(&router, address, &origin, &cookie).await;
        let (status, mut sidebar) = upgrade(address, &origin, Some(&ticket), None).await;
        assert_eq!(status, 101);
        subscribe_create_shell(&mut sidebar, "bound-shell", json!({
            "afterSequence": create_sequence, "requestCompletionMarker": true,
            "httpSnapshotFallback": true,
            "knownProjectIdentities": startup_shell["projectIdentities"],
        })).await;
        let caught_up = frame_json(&mut sidebar).await;
        assert_eq!(caught_up["requestId"], "bound-shell");
        assert_eq!(caught_up["values"], json!([{"kind":"synchronized"}]));
        send_json(&mut sidebar, json!({"_tag":"Ack","requestId":"bound-shell"})).await;
        Some(sidebar)
    };
    send_json(&mut socket, exact("fresh-send")).await;
    let accepted = timeout(Duration::from_secs(2), frame_json(&mut socket))
        .await.expect("Send reply");
    let send_sequence = accepted["exit"]["value"]["sequence"].as_u64().unwrap();
    assert!(send_sequence > create_sequence);
    assert_eq!(accepted, ack("fresh-send", send_sequence));
    assert_eq!(phase_reads::get(address, shell_path, Some(&cookie), false).await.0, 409);

    send_json(&mut socket, exact("replay-same-receipt")).await;
    assert_eq!(
        timeout(Duration::from_secs(2), frame_json(&mut socket))
            .await.expect("exact Send receipt replay"),
        ack("replay-same-receipt", send_sequence)
    );
    if let Some(sidebar) = &mut sidebar {
        assert!(timeout(Duration::from_millis(150), frame_json(sidebar)).await.is_err());
    }
    finish.send(()).unwrap();
    let projection = timeout(Duration::from_secs(3), async {
        loop {
            send_json(&mut socket, open_thread("open-completed", thread)).await;
            let frame = frame_json(&mut socket).await;
            if frame["exit"]["_tag"] == "Success" {
                break frame["exit"]["value"].clone();
            }
            assert_eq!(frame, unavailable_projection("open-completed", thread));
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("completed projection before owner retirement");
    assert_eq!(projection["thread"]["id"], thread);
    assert_eq!(projection["messages"][1]["text"], REPLY);
    assert_completed_thread_find(&mut socket, thread, &projection["messages"][1]["id"]).await;
    assert_completed_project_search(
        &mut socket,
        thread,
        create_scope.project.as_str(),
        &projection["messages"][1]["id"],
    )
    .await;
    assert_original_labels(&mut socket, thread, create_scope.project.as_str()).await;
    phase_reads::after_reply(address, &cookie, thread, REPLY).await;
    let assistant = &projection["visibleTurnItems"][1];
    let assistant_id = assistant["sourceItemId"].as_str().unwrap();
    let turn_item = |id, thread, item, revision: Option<&str>| {
        let mut payload = json!({"threadId":thread,"itemId":item});
        if let Some(revision) = revision {
            payload["revision"] = json!(revision);
        }
        json!({"_tag":"Request","id":id,"tag":"orchestration.getTurnItem",
               "headers":[],"payload":payload})
    };
    for (id, revision) in [
        ("saved-item", None),
        ("saved-item-revision", Some(assistant["item"]["updatedAt"].as_str().unwrap())),
        ("saved-item-stale", Some("stale-client-cache-hint")),
    ] {
        send_json(&mut socket, turn_item(id, thread, assistant_id, revision)).await;
        let reply = frame_json(&mut socket).await;
        assert_eq!(reply["requestId"], id);
        assert_eq!(reply["exit"]["_tag"], "Success");
        assert_eq!(reply["exit"]["value"], json!({"item":assistant["item"]}));
        assert_eq!(reply["exit"]["value"]["item"]["text"], REPLY);
    }
    send_json(&mut socket, turn_item("missing-item", thread, "not-in-this-thread", None)).await;
    let missing = frame_json(&mut socket).await;
    assert_eq!(missing["requestId"], "missing-item");
    assert_eq!(missing["exit"]["_tag"], "Success");
    assert_eq!(missing["exit"]["value"], json!({"item":null}));
    send_json(&mut socket, turn_item("foreign-item", "other-thread", assistant_id, None)).await;
    let denied = frame_json(&mut socket).await;
    assert_eq!(denied["requestId"], "foreign-item");
    assert_eq!(denied["exit"]["_tag"], "Failure");
    assert_eq!(
        denied["exit"]["cause"][0]["error"],
        json!({"_tag":"OrchestrationV2GetThreadProjectionError",
               "threadId":"other-thread","message":"Failed to load turn item"})
    );
    let (status, shell) = phase_reads::get(address, shell_path, Some(&cookie), false).await;
    assert_eq!(status, 200);
    let shell: Value = serde_json::from_slice(&shell).unwrap();
    assert!(shell["snapshotSequence"].as_u64().unwrap() > send_sequence);
    assert_eq!(shell["projects"], startup_shell["projects"]);
    assert_eq!(shell["projectIdentities"], startup_shell["projectIdentities"]);
    let [shell_thread] = shell["threads"].as_array().unwrap().as_slice() else {
        panic!("expected one completed shell thread");
    };
    assert_eq!(shell_thread["id"], thread);
    assert_eq!(shell_thread["title"], "Created before signed reconnect");
    assert_eq!(shell_thread["latestRunId"], projection["runs"][0]["id"]);
    assert_eq!(shell_thread["latestRunCompletedAt"], projection["runs"][0]["completedAt"]);
    assert_eq!(shell_thread["visibleItemCount"], 2);
    if let Some(mut sidebar) = sidebar {
        let live = frame_json(&mut sidebar).await;
        let delta = json!({"kind":"thread.updated","sequence":shell["snapshotSequence"],
                           "location":"active","thread":shell_thread});
        assert_eq!(live["requestId"], "bound-shell");
        assert_eq!(live["values"], json!([delta]));
        send_json(&mut sidebar, json!({
            "_tag":"Interrupt","requestId":"bound-shell","interruptors":[]
        })).await;
        let interrupted = frame_json(&mut sidebar).await;
        assert_eq!(interrupted["requestId"], "bound-shell");
        assert_eq!(interrupted["exit"]["cause"][0]["_tag"], "Interrupt");

        let ticket = mint(&router, address, &origin, &cookie).await;
        let (status, mut replay) = upgrade(address, &origin, Some(&ticket), None).await;
        assert_eq!(status, 101);
        subscribe_create_shell(&mut replay, "bound-replay", json!({
            "afterSequence": create_sequence, "requestCompletionMarker": true,
            "httpSnapshotFallback": true,
        })).await;
        let caught_up = frame_json(&mut replay).await;
        assert_eq!(caught_up["requestId"], "bound-replay");
        assert_eq!(caught_up["values"], json!([delta, {"kind":"synchronized"}]));
    }

    let request_family = |id, thread| json!({
        "_tag":"Request","id":id,"tag":"orchestration.getThreadFamily","headers":[],
        "payload":{"threadId":thread}
    });
    send_json(&mut socket, request_family("actual-family", thread)).await;
    let reply = frame_json(&mut socket).await;
    assert_eq!(reply["requestId"], "actual-family");
    assert_eq!(reply["exit"]["_tag"], "Success");
    assert_eq!(
        reply["exit"]["value"],
        json!({"snapshotSequence":shell["snapshotSequence"],"threads":shell["threads"]})
    );
    send_json(&mut socket, request_family("foreign-family", "some-other-thread")).await;
    let denied = frame_json(&mut socket).await;
    assert_eq!(denied["requestId"], "foreign-family");
    assert_eq!(denied["exit"]["_tag"], "Failure");
    assert_eq!(
        denied["exit"]["cause"][0]["error"],
        json!({"_tag":"OrchestrationV2GetShellSnapshotError",
               "message":"Thread family unavailable"})
    );
    assert_eq!(phase_reads::get(address, shell_path, None, false).await.0, 401);
    assert_eq!(phase_reads::get(address, shell_path, Some(&cookie), true).await.0, 401);
    assert_eq!(project_reads::assert_snapshot(&router, address, &cookie, create_scope.project.as_str()).await, project);

    // The router and upgraded socket hold the active phase's owner. Close
    // both only after the reply is durable so the actor can retire its peer.
    drop(socket);
    drop(router);
    shutdown.send(()).unwrap();
    timeout(Duration::from_secs(2), server).await.expect("listener shutdown").unwrap().unwrap();
    timeout(Duration::from_secs(2), peer).await.expect("mock peer exit").unwrap();
    // The actor consumes the EOF witness and reopens the actual same store
    // read-only before delivering its durable proof.
    let reopened = timeout(Duration::from_secs(3), reopen_actor)
        .await.expect("read-only reopen").unwrap().unwrap();
    let turn = reopened.turn();
    assert_eq!(turn.ordinal, 1);
    assert_eq!(turn.command_id.as_str(), command);
    assert_eq!(turn.text, PROMPT);
    assert_eq!(turn.reply, REPLY);
    assert_eq!(
        reopened.display_export().unwrap().title(),
        "Created before signed reconnect"
    );

    timeout(Duration::from_secs(2), create_actor).await.expect("Create task shutdown").unwrap();
}


/// Verify the authorized mutation and its one durable shell sequence over TCP.
async fn rename_project_over_http(
    address: SocketAddr,
    origin: &str,
    cookie: &str,
    prior: &Value,
    socket: &mut BufReader<TcpStream>,
) -> Value {
    use super::phased_bound_reads::wire_test::get;
    const SHELL: &str = "/api/orchestration/shell";

    let (status, wire) = get(address, SHELL, Some(cookie), false).await;
    assert_eq!(status, 200);
    let prior_shell: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(prior_shell["projects"][0]["title"], prior["title"]);
    assert_eq!(prior_shell["threads"], json!([]));

    let rename = json!({
        "type": "project.update",
        "commandId": Uuid::new_v4().to_string(),
        "projectId": prior["id"],
        "title": RENAMED_PROJECT,
    });
    let mut foreign = rename.clone();
    foreign["projectId"] = json!(Uuid::new_v4().to_string());
    assert_eq!(
        mutate_project_http(address, origin, Some(cookie), &foreign).await.0,
        400
    );
    assert_eq!(mutate_project_http(address, origin, None, &rename).await.0, 401);
    assert_eq!(
        mutate_project_http(address, "http://foreign.invalid", Some(cookie), &rename).await.0,
        403
    );
    let invoke = |id, payload: &Value| json!({
        "_tag":"Request", "id":id, "tag":"projects.mutate", "headers":[], "payload":payload
    });
    send_json(socket, invoke("foreign-rename", &foreign)).await;
    let denied = frame_json(socket).await;
    assert_eq!(denied["requestId"], "foreign-rename");
    assert_eq!(denied["exit"]["cause"][0]["error"]["_tag"], "ProjectMutationError");
    assert_eq!(denied["exit"]["cause"][0]["error"]["commandId"], rename["commandId"]);

    send_json(socket, invoke("rename-original", &rename)).await;
    let accepted = frame_json(socket).await;
    assert_eq!(accepted["requestId"], "rename-original");
    assert_eq!(accepted["exit"]["_tag"], "Success");
    let actual = accepted["exit"]["value"].clone();
    let (status, result) = mutate_project_http(address, origin, Some(cookie), &rename).await;
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_slice::<Value>(&result).unwrap(), actual);
    send_json(socket, invoke("rename-cross-replay", &rename)).await;
    let replayed = frame_json(socket).await;
    assert_eq!(replayed["requestId"], "rename-cross-replay");
    assert_eq!(replayed["exit"], accepted["exit"]);
    assert!(actual.get("project").is_none());
    assert!(actual.get("hasCustomTitle").is_none());
    assert_eq!(actual["id"], prior["id"]);
    assert_eq!(actual["workspaceRoot"], prior["workspaceRoot"]);
    assert_eq!(actual["createdAt"], prior["createdAt"]);
    assert_eq!(actual["deletedAt"], Value::Null);
    assert_eq!(actual["title"], RENAMED_PROJECT);
    assert!(actual["updatedAt"].as_str().unwrap().parse::<jiff::Timestamp>().is_ok());
    assert_eq!(
        mutate_project_http(address, origin, Some(cookie), &rename).await,
        (200, result)
    );

    let mut changed = rename;
    changed["title"] = json!("Different content for the same command");
    send_json(socket, invoke("changed-rename", &changed)).await;
    let denied = frame_json(socket).await;
    assert_eq!(denied["requestId"], "changed-rename");
    assert_eq!(denied["exit"]["cause"][0]["error"]["_tag"], "ProjectMutationError");
    assert_eq!(denied["exit"]["cause"][0]["error"]["commandId"], changed["commandId"]);
    assert_eq!(
        mutate_project_http(address, origin, Some(cookie), &changed).await.0,
        400
    );
    let (status, wire) = get(address, SHELL, Some(cookie), false).await;
    assert_eq!(status, 200);
    let current: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(
        current["snapshotSequence"].as_u64().unwrap(),
        prior_shell["snapshotSequence"].as_u64().unwrap() + 1
    );
    assert_eq!(current["threads"], json!([]));
    let [project] = current["projects"].as_array().unwrap().as_slice() else {
        panic!("one renamed Project in the verified shell");
    };
    assert_eq!(project["id"], actual["id"]);
    assert_eq!(project["title"], actual["title"]);
    assert_eq!(project["updatedAt"], actual["updatedAt"]);
    assert_eq!(project["hasCustomTitle"], true);
    actual
}

// Exercise the original stream lifecycle over a real signed socket. Ping
// must receive the next control reply after ACK (not a premature Exit).
async fn confirm_config_subscription(socket: &mut BufReader<TcpStream>, id: &str) -> Value {
    send_json(socket, json!({"_tag":"Request","id":id,"tag":"subscribeServerConfig",
        "headers":[],"payload":{"omitKeybindings":true}})).await;
    let frame = timeout(Duration::from_secs(2), frame_json(socket))
        .await.expect("config snapshot");
    assert_eq!(frame["_tag"], "Chunk");
    assert_eq!(frame["requestId"], id);
    let [snapshot] = frame["values"].as_array().unwrap().as_slice() else {
        panic!("one config snapshot");
    };
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(snapshot["version"], 1);
    send_json(socket, json!({"_tag":"Ack","requestId":id})).await;
    send_json(socket, json!({"_tag":"Ping"})).await;
    let pong = timeout(Duration::from_secs(2), frame_json(socket))
        .await.expect("scope stays live after config ACK");
    assert_eq!(pong, json!({"_tag":"Pong"}));
    send_json(socket, json!({"_tag":"Interrupt","requestId":id})).await;
    let interrupted = timeout(Duration::from_secs(2), frame_json(socket))
        .await.expect("config interruption");
    assert_eq!(interrupted, json!({"_tag":"Exit","requestId":id,
        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}}));
    snapshot["config"].clone()
}

async fn assert_actual_lifecycle_welcome(
    socket: &mut BufReader<TcpStream>,
    id: &str,
    config: &Value,
    project: &Value,
) {
    send_json(socket, json!({"_tag":"Request","id":id,"tag":"subscribeServerLifecycle",
        "headers":[],"payload":{}})).await;
    let frame = timeout(Duration::from_secs(2), frame_json(socket)).await.expect("welcome");
    assert_eq!(frame, json!({
        "_tag":"Chunk", "requestId":id, "values":[{
            "version":1, "sequence":1, "type":"welcome",
            "payload":{"environment":config["environment"],"cwd":project["workspaceRoot"],
                       "projectName":project["title"]}
        }]
    }));
    send_json(socket, json!({"_tag":"Ack","requestId":id})).await;
    send_json(socket, json!({"_tag":"Ping"})).await;
    assert_eq!(
        timeout(Duration::from_secs(2), frame_json(socket)).await.expect("live after welcome ACK"),
        json!({"_tag":"Pong"})
    );
    send_json(socket, json!({"_tag":"Interrupt","requestId":id})).await;
    assert_eq!(
        timeout(Duration::from_secs(2), frame_json(socket)).await.expect("welcome stream interrupt"),
        json!({"_tag":"Exit","requestId":id,
           "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
    );
}

async fn assert_completed_thread_find(
    socket: &mut BufReader<TcpStream>,
    thread: &str,
    assistant_id: &Value,
) {
    let search = |id, thread_id, query| json!({
        "_tag":"Request", "tag":"orchestration.searchThread", "id":id,
        "headers":[], "payload":{"threadId":thread_id, "query":query, "theme":"dark"}
    });
    send_json(socket, search("find-reply", thread, "belongs to the signed")).await;
    let found = frame_json(socket).await;
    assert_eq!(found["requestId"], "find-reply");
    let found = &found["exit"]["value"];
    assert_eq!(found["totalMatches"], 1);
    assert_eq!(found["match"]["entryId"], *assistant_id);
    assert!(found["snapshotSequence"].as_u64().unwrap() > 0);

    send_json(socket, search("find-absent", thread, "unmatched example")).await;
    let absent = frame_json(socket).await;
    assert_eq!(absent["requestId"], "find-absent");
    assert_eq!(absent["exit"]["value"]["totalMatches"], 0);
    assert_eq!(absent["exit"]["value"]["match"], Value::Null);

    send_json(socket, search("find-foreign", "foreign-thread", "belongs")).await;
    let foreign = frame_json(socket).await;
    assert_eq!(foreign["requestId"], "find-foreign");
    assert_eq!(foreign["exit"]["_tag"], "Failure");
    assert_eq!(
        foreign["exit"]["cause"][0]["error"]["_tag"],
        "OrchestrationV2SearchThreadError"
    );
    assert_completed_thread_find_stream(socket, thread, assistant_id, found).await;
}

async fn assert_completed_thread_find_stream(
    socket: &mut BufReader<TcpStream>,
    thread: &str,
    assistant_id: &Value,
    expected: &Value,
) {
    let find = |id, thread, query| {
        json!({
            "_tag":"Request","tag":"orchestration.searchThreadStream","id":id,"headers":[],
            "payload":{"threadId":thread,"query":query,"theme":"dark"}
        })
    };
    let ack = |id| json!({"_tag":"Ack","requestId":id});
    let ping = json!({"_tag":"Ping"});
    send_json(socket, find("stream-hit", thread, "belongs to the signed")).await;
    let preview = frame_json(socket).await;
    assert_eq!(preview["_tag"], "Chunk");
    assert_eq!(preview["requestId"], "stream-hit");
    assert_eq!(preview["values"][0]["match"]["entryId"], *assistant_id);
    assert_eq!(preview["values"][0]["snapshotSequence"], expected["snapshotSequence"]);
    assert_eq!(preview["values"][0]["complete"], false);

    send_json(socket, ack("not-the-active-search")).await;
    send_json(socket, ping.clone()).await;
    assert_eq!(frame_json(socket).await, json!({"_tag":"Pong"}));
    send_json(socket, ack("stream-hit")).await;
    let complete = frame_json(socket).await;
    assert_eq!(complete["_tag"], "Chunk");
    assert_eq!(complete["requestId"], "stream-hit");
    assert_eq!(complete["values"], json!([expected]));
    send_json(socket, ack("stream-hit")).await;
    assert_eq!(
        frame_json(socket).await,
        json!({"_tag":"Exit","requestId":"stream-hit","exit":{"_tag":"Success","value":null}})
    );

    send_json(socket, find("stream-absent", thread, "unmatched example")).await;
    let miss = frame_json(socket).await;
    assert_eq!(miss["_tag"], "Chunk");
    assert_eq!(miss["requestId"], "stream-absent");
    assert_eq!(miss["values"][0]["totalMatches"], 0);
    assert_eq!(miss["values"][0]["snapshotSequence"], expected["snapshotSequence"]);
    send_json(socket, json!({"_tag":"Interrupt","requestId":"stream-absent"})).await;
    assert_eq!(
        frame_json(socket).await,
        json!({"_tag":"Exit","requestId":"stream-absent",
              "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
    );
    send_json(socket, ack("stream-absent")).await;
    send_json(socket, ping).await;
    assert_eq!(frame_json(socket).await, json!({"_tag":"Pong"}));

    send_json(socket, find("stream-foreign", "foreign-thread", "belongs")).await;
    let denied = frame_json(socket).await;
    assert_eq!(denied["_tag"], "Exit");
    assert_eq!(denied["requestId"], "stream-foreign");
    assert_eq!(denied["exit"]["_tag"], "Failure");
    assert_eq!(
        denied["exit"]["cause"][0]["error"]["_tag"],
        "OrchestrationV2SearchThreadError"
    );
}

async fn assert_completed_project_search(
    socket: &mut BufReader<TcpStream>,
    thread: &str,
    project: &str,
    assistant_id: &Value,
) {
    let search = |id, payload| {
        json!({
            "_tag": "Request", "tag": "orchestration.searchThreads", "id": id,
            "headers": [], "payload": payload,
        })
    };
    send_json(
        socket,
        search(
            "global-reply",
            json!({
                "query": "belongs to the signed", "projectIds": [project], "limit": 1,
            }),
        ),
    )
    .await;
    let result = frame_json(socket).await;
    assert_eq!(result["requestId"], "global-reply");
    assert_eq!(result["exit"]["_tag"], "Success");
    let [hit] = result["exit"]["value"]["matches"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("the saved assistant reply must be searchable");
    };
    assert_eq!(hit["threadId"], thread);
    assert_eq!(hit["projectId"], project);
    assert_eq!(hit["messageId"], *assistant_id);
    assert_eq!(hit["source"], "assistant");
    assert!(
        hit["snippet"]
            .as_str()
            .unwrap()
            .contains("belongs to the signed")
    );

    send_json(
        socket,
        search("global-miss", json!({"query": "unmatched example"})),
    )
    .await;
    let result = frame_json(socket).await;
    assert_eq!(result["requestId"], "global-miss");
    assert_eq!(result["exit"]["_tag"], "Success");
    assert_eq!(result["exit"]["value"], json!({"matches": []}));

    send_json(
        socket,
        search(
            "global-foreign",
            json!({
                "query": "belongs", "projectIds": ["unowned-project"],
            }),
        ),
    )
    .await;
    let result = frame_json(socket).await;
    assert_eq!(result["requestId"], "global-foreign");
    assert_eq!(result["exit"]["_tag"], "Failure");
    assert_eq!(
        result["exit"]["cause"][0]["error"]["_tag"],
        "OrchestrationSearchThreadsError"
    );
}

async fn assert_original_labels(socket: &mut BufReader<TcpStream>, thread: &str, project: &str) {
    let title = "Created before signed reconnect";
    for (id, tag, value) in [
        ("titles", "orchestration.getThreadTitles", json!({(thread): title})),
        ("links", "orchestration.getThreadLinkMetadata", json!({(thread): {"title":title,"projectId":project}})),
    ] {
        send_json(socket, json!({
            "_tag":"Request","tag":tag,"id":id,"headers":[],
            "payload":{"threadIds":[thread,"unknown-label-thread"]},
        })).await;
        let reply = timeout(Duration::from_secs(2), frame_json(socket)).await.expect("private labels");
        assert_eq!(reply, json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":value}}));
    }
}

async fn exercise() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (stream, synthetic) = duplex(4096);
    let (finish, hold) = oneshot::channel();
    let (eof, closed) = oneshot::channel();
    let peer = tokio::spawn(run_peer(synthetic, hold, eof));
    let (owner, scope, actor) = provision_generated_original_dispatch(address, stream, closed)
        .await
        .unwrap();
    let thread = scope.thread().as_str().to_owned();
    let command = scope.command().as_str().to_owned();
    let actor = spawn_local(actor);
    let auth = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce))
        .unwrap()
        .with_private_original_bound_dispatch(owner, scope)
        .unwrap();
    let router = routes(auth);
    let anonymous = browser_post(&router, address, &origin, TICKET, None, None).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let cookie = sign_in(&router, address, &origin, &nonce).await;
    let foreign = "http://foreign.invalid";
    let crossed = browser_post(&router, address, foreign, TICKET, Some(&cookie), None).await;
    assert_eq!(crossed.status(), StatusCode::FORBIDDEN);
    let ticket = mint(&router, address, &origin, &cookie).await;
    drop(nonce);
    let (shutdown, server) = serve(listener, router);

    // A cookie cannot be used in place of a ticket, and another origin
    // cannot open/consume the signed ticket before the legitimate client.
    let (unsigned, _) = upgrade(address, &origin, None, Some(&cookie)).await;
    assert_eq!(unsigned, 400); // The dedicated query requires a one-use ticket.
    let (wrong_origin, _) = upgrade(address, foreign, Some(&ticket), None).await;
    assert_eq!(wrong_origin, 403);
    let (ok, mut socket) = upgrade(address, &origin, Some(&ticket), None).await;
    assert_eq!(ok, 101);
    let (reused, _) = upgrade(address, &origin, Some(&ticket), None).await;
    assert!(matches!(reused, 401 | 403));

    send_json(&mut socket, open_thread("before-send", &thread)).await;
    assert_eq!(
        frame_json(&mut socket).await,
        unavailable_projection("before-send", &thread)
    );
    let other = Uuid::new_v4().to_string();
    send_json(&mut socket, open_thread("wrong-thread", &other)).await;
    assert_eq!(
        frame_json(&mut socket).await,
        unavailable_projection("wrong-thread", &other)
    );

    let message = Uuid::new_v4().to_string();
    let exact = |id, text| dispatch(id, &thread, &command, &message, text);
    send_json(&mut socket, exact("signed-1", PROMPT)).await;
    let actual = frame_json(&mut socket).await;
    let seq = actual["exit"]["value"]["sequence"]
        .as_u64()
        .filter(|seq| *seq > 2 && *seq <= 9_007_199_254_740_991)
        .expect("real original acceptance sequence, not the create receipt");
    assert_eq!(actual, ack("signed-1", seq));
    send_json(&mut socket, exact("signed-retry", PROMPT)).await;
    assert_eq!(frame_json(&mut socket).await, ack("signed-retry", seq));
    send_json(&mut socket, exact("signed-changed", "A different prompt")).await;
    let rejected = frame_json(&mut socket).await;
    assert_eq!(rejected["_tag"], "Exit");
    assert_eq!(rejected["requestId"], "signed-changed");
    assert_eq!(rejected["exit"]["_tag"], "Failure");
    assert_eq!(
        rejected["exit"]["cause"][0]["error"]["_tag"],
        "OrchestrationV2DispatchCommandError"
    );

    send_json(&mut socket, open_thread("pending", &thread)).await;
    assert_eq!(
        frame_json(&mut socket).await,
        unavailable_projection("pending", &thread)
    );

    finish.send(()).unwrap();
    let projection = timeout(Duration::from_secs(3), async {
        loop {
            send_json(&mut socket, open_thread("open-completed", &thread)).await;
            let frame = frame_json(&mut socket).await;
            assert_eq!(frame["_tag"], "Exit");
            assert_eq!(frame["requestId"], "open-completed");
            if frame["exit"]["_tag"] == "Success" {
                break frame["exit"]["value"].clone();
            }
            assert_eq!(frame, unavailable_projection("open-completed", &thread));
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("the verified projection of the completed signed Send");
    assert_eq!(projection["thread"]["id"], thread);
    assert_eq!(projection["thread"]["createdBy"], "user");
    assert_eq!(projection["thread"]["creationSource"], "web");
    assert!(projection["thread"].get("historyOrigin").is_none());
    assert_eq!(
        projection["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| (
                message["role"].as_str().unwrap(),
                message["text"].as_str().unwrap(),
            ))
            .collect::<Vec<_>>(),
        [("user", PROMPT), ("assistant", REPLY)]
    );
    assert_eq!(projection["visibleTurnItems"].as_array().unwrap().len(), 2);
    assert!(projection.get("snapshotSequence").is_none());
    assert!(projection.get("historyCursor").is_none());

    send_json(&mut socket, open_thread("reopen", &thread)).await;
    assert_eq!(
        frame_json(&mut socket).await,
        json!({"_tag":"Exit","requestId":"reopen","exit":{"_tag":"Success","value":projection}})
    );
    drop(socket);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    peer.await.unwrap();
    // The actor consumes the EOF witness, closes its local transport and
    // reopens the same database read-only before returning this pair.
    let reopened = actor.await.unwrap().unwrap();
    let turn = reopened.turn();
    assert_eq!(turn.ordinal, 1);
    assert_eq!(turn.command_id.as_str(), command);
    assert_eq!(turn.text, PROMPT);
    assert_eq!(turn.reply, REPLY);
}

fn dispatch(id: &str, thread: &str, command: &str, message: &str, text: &str) -> Value {
    json!({
        "_tag":"Request","id":id,"tag":"orchestration.dispatchCommand","headers":[],
        "payload":{"type":"message.dispatch","commandId":command,
            "threadId":thread,"messageId":message,"createdBy":"user","creationSource":"web",
            "text":text,"attachments":[],"dispatchMode":{"type":"start_immediately"}}
    })
}

fn open_thread(id: &str, thread: &str) -> Value {
    json!({"_tag":"Request","id":id,"tag":"orchestration.getThreadProjection",
        "headers":[],"payload":{"threadId":thread}})
}

fn unavailable_projection(id: &str, thread: &str) -> Value {
    json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Failure","cause":[{
        "_tag":"Fail","error":{"_tag":"OrchestrationV2GetThreadProjectionError",
            "threadId":thread,"message":"The original thread projection is unavailable."}
    }]}})
}

fn ack(id: &str, sequence: u64) -> Value {
    json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":{"sequence":sequence}}})
}

async fn run_peer(stream: DuplexStream, gate: oneshot::Receiver<()>, eof: oneshot::Sender<()>) {
    let (reader, writer) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(reader), writer);
    for (method, result) in [
        (
            "initialize",
            json!({"protocolVersion":2,"info":{"name":"authored-fixture","version":"1"}}),
        ),
        (
            "session/new",
            json!({"sessionId":NATIVE_SESSION,"configOptions":[{
                "configId":"model","name":"Fixture model","category":"model",
                "type":"select","currentValue":MODEL,
                "options":[{"value":MODEL,"name":"Fixture model"}]
            }]}),
        ),
        ("session/prompt", json!({})),
    ] {
        let Some(Frame::Request {
            id,
            method: actual,
            params: Some(params),
        }) = peer.read_frame().await.unwrap()
        else {
            panic!("missing expected synthetic ACP operation");
        };
        assert_eq!(actual, method);
        if method == "session/prompt" {
            assert_eq!(
                params,
                json!({"sessionId":NATIVE_SESSION,"prompt":[{"type":"text","text":PROMPT}]})
            );
        }
        peer.write_frame(&Frame::Success { id, result })
            .await
            .unwrap();
    }
    gate.await.unwrap();
    for update in [
        json!({"sessionUpdate":"agent_message_chunk","messageId":"authored-fixture-reply","content":{"type":"text","text":REPLY}}),
        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
    ] {
        peer.write_frame(&Frame::Notification {
            method: "session/update".to_owned(),
            params: Some(json!({"sessionId":NATIVE_SESSION,"update":update})),
        })
        .await
        .unwrap();
    }
    assert!(
        peer.read_frame().await.unwrap().is_none(),
        "the signed replay must not cause another ACP request"
    );
    eof.send(()).unwrap();
}

async fn browser_post(
    router: &Router,
    address: SocketAddr,
    origin: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Response<Body> {
    let mut request = Request::post(path)
        .header(header::HOST, address.to_string())
        .header(header::ORIGIN, origin);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let body = if let Some(body) = body {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn sign_in(router: &Router, address: SocketAddr, origin: &str, nonce: &str) -> String {
    let session = browser_post(
        router,
        address,
        origin,
        AUTH_BROWSER_SESSION_PATH,
        None,
        Some(json!({"credential":nonce})),
    )
    .await;
    assert_eq!(session.status(), StatusCode::OK);
    let cookie = session
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    cookie.split(';').next().unwrap().to_owned()
}

async fn mint(router: &Router, address: SocketAddr, origin: &str, cookie: &str) -> String {
    let response = browser_post(router, address, origin, TICKET, Some(cookie), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    let expires = payload["expiresAt"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    let seconds = expires.as_second() - jiff::Timestamp::now().as_second();
    assert!((1..=31).contains(&seconds));
    let ticket = payload["ticket"].as_str().unwrap();
    assert!(ticket.len() == 64 && ticket.bytes().all(|byte| byte.is_ascii_hexdigit()));
    ticket.to_owned()
}

fn serve(
    listener: TcpListener,
    router: Router,
) -> (
    oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let (shutdown, stop) = oneshot::channel::<()>();
    let job = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stop.await;
            })
            .await
    });
    (shutdown, job)
}

async fn upgrade(
    address: SocketAddr,
    origin: &str,
    ticket: Option<&str>,
    cookie: Option<&str>,
) -> (u16, BufReader<TcpStream>) {
    let mut tcp = TcpStream::connect(address).await.unwrap();
    let suffix = ticket.map_or_else(String::new, |ticket| format!("&wsTicket={ticket}"));
    let cookie = cookie.map_or_else(String::new, |cookie| format!("Cookie: {cookie}\r\n"));
    let request = format!(
        "GET /ws?orchestrationProtocol=2{suffix} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{cookie}\r\n"
    );
    tcp.write_all(request.as_bytes()).await.unwrap();
    let mut socket = BufReader::new(tcp);
    let mut headers = Vec::new();
    {
        let mut limited = (&mut socket).take(HTTP_LIMIT);
        loop {
            assert!(limited.read_until(b'\n', &mut headers).await.unwrap() > 0);
            if headers.ends_with(b"\r\n\r\n") {
                break;
            }
        }
    }
    let headers = std::str::from_utf8(&headers).unwrap();
    let status = headers
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    if status == 101 {
        assert!(headers.lines().any(|line| {
            line.eq_ignore_ascii_case("sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
        }));
    }
    (status, socket)
}

async fn subscribe_create_shell(socket: &mut BufReader<TcpStream>, id: &str, payload: Value) {
    send_json(socket, json!({
        "_tag":"Request", "tag":"orchestration.subscribeShell",
        "id": id, "headers": [], "payload": payload
    })).await;
}

async fn send_json(socket: &mut BufReader<TcpStream>, value: Value) {
    let data = value.to_string();
    assert!(data.len() <= 1024);
    let mut frame = vec![0x81];
    if data.len() < 126 {
        frame.push(0x80 | data.len() as u8);
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
    }
    let mask = Uuid::new_v4().into_bytes();
    frame.extend_from_slice(&mask[..4]);
    frame.extend(
        data.bytes()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index % 4]),
    );
    socket.get_mut().write_all(&frame).await.unwrap();
}

async fn read_frame(socket: &mut BufReader<TcpStream>) -> (u8, Vec<u8>) {
    let mut header = [0_u8; 2];
    socket.read_exact(&mut header).await.unwrap();
    assert_eq!(header[0] & 0xf0, 0x80);
    assert_eq!(header[1] & 0x80, 0);
    let length = match header[1] {
        126 => {
            let mut raw = [0_u8; 2];
            socket.read_exact(&mut raw).await.unwrap();
            usize::from(u16::from_be_bytes(raw))
        }
        127 => panic!("unexpected large fixture frame"),
        length => usize::from(length),
    };
    assert!(length <= HTTP_LIMIT as usize);
    let mut body = vec![0; length];
    socket.read_exact(&mut body).await.unwrap();
    (header[0] & 0x0f, body)
}

async fn frame_json(socket: &mut BufReader<TcpStream>) -> Value {
    let (opcode, frame) = read_frame(socket).await;
    assert_eq!(opcode, 1);
    serde_json::from_slice(&frame).unwrap()
}

#[cfg(target_os = "linux")]
const PHASED_RENDERER_JS: &str = "export const localFixture = true;";
#[cfg(target_os = "linux")]
const PHASED_RENDERER_INDEX: &str =
    r#"<!doctype html><script type="module" src="/assets/phase-Loopback1.js"></script>"#;

#[cfg(target_os = "linux")]
fn attach_phased_renderer_fixture(
    router: Router,
    address: SocketAddr,
) -> (tempfile::TempDir, Router) {
    let renderer = tempfile::tempdir().unwrap();
    let dist = renderer.path();
    std::fs::create_dir(dist.join("assets")).unwrap();
    std::fs::create_dir(dist.join(".vite")).unwrap();
    std::fs::write(dist.join("index.html"), PHASED_RENDERER_INDEX).unwrap();
    std::fs::write(
        dist.join(".vite/manifest.json"),
        r#"{"index.html":{"file":"assets/phase-Loopback1.js"}}"#,
    )
    .unwrap();
    std::fs::write(dist.join("assets/phase-Loopback1.js"), PHASED_RENDERER_JS).unwrap();
    let router = crate::renderer_static::RendererDist::open(dist)
        .unwrap()
        .mount_for_origin(router, address);
    (renderer, router)
}

#[cfg(target_os = "linux")]
async fn assert_phased_renderer_assets(address: SocketAddr) {
    for (path, mime, expected) in [
        ("/", "text/html; charset=utf-8", PHASED_RENDERER_INDEX),
        (
            "/assets/phase-Loopback1.js",
            "text/javascript; charset=utf-8",
            PHASED_RENDERER_JS,
        ),
    ] {
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket
            .write_all(
                format!(
                    "GET {path} HTTP/1.1\r\nHost: {address}\r\nAccept: {mime}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut response = Vec::new();
        socket.take(8192).read_to_end(&mut response).await.unwrap();
        let body = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let headers = std::str::from_utf8(&response[..body])
            .unwrap()
            .to_ascii_lowercase();
        assert!(headers.starts_with("http/1.1 200 "));
        assert!(headers.contains(&format!("\r\ncontent-type: {mime}\r\n")));
        assert!(headers.contains("\r\nx-content-type-options: nosniff\r\n"));
        assert_eq!(&response[body..], expected.as_bytes());
    }
}
