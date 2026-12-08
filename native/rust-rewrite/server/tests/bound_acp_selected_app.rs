//! An exact selected catalog thread reaches bounded synthetic ACP Sends.
//! The supervisor owns fresh private state and injects in-memory duplex data.

#![cfg(unix)]

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, Response, StatusCode, header},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use t3_native_server::{
    acp_transport::{AcpTransport, Frame, RequestId},
    native_project_store::{Command, SupervisorDisposableCatalog},
    services::orch_engine::{
        bound_acp_app_handoff::{
            BoundAcpAppAccess, BoundAcpAppHost, activate_selected_bound_acp_app,
            activate_selected_natural_two_slot_bound_acp_app,
            activate_selected_second_stoppable_bound_acp_app, prepare_selected_bound_acp_app,
            provision_selected_bound_acp_app, provision_selected_retained_bound_acp_app,
        },
        bound_acp_retained_http::{BoundAcpRetainedAccess, provision_selected_retained_readonly},
        ids::{CommandId, ProviderInstanceId},
    },
};
use tokio::{
    io::{
        AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split,
    },
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::LocalSet,
    time::timeout,
};
use tower::ServiceExt;
use uuid::Uuid;

const MODEL: &str = "selected-fixture-model";
const PROJECT_TITLE: &str = "Selected project with its authored title";
const THREAD_TITLE: &str = "Selected thread with its authored title";
const PROMPT: &str = "Show exactly this selected synthetic thread.";
const REPLY: &str = "One response on the selected fixture only.";
const SECOND_PROMPT: &str = "Continue this exact selected synthetic thread.";
const SECOND_REPLY: &str = "A second response on the same selected fixture.";
const PEER_SESSION: &str = "selected-disposable-transport";
const TEST_LIMIT: Duration = Duration::from_secs(10);

#[tokio::test]
async fn selected_native_catalog_pair_can_run_one_bound_prompt_without_replay() {
    timeout(TEST_LIMIT, LocalSet::new().run_until(exercise_selected()))
        .await
        .expect("selected ACP one-turn test deadline");
}

async fn exercise_selected() {
    let catalog = SupervisorDisposableCatalog::new().unwrap();
    let (project, thread) = create_pair(&catalog, PROJECT_TITLE, THREAD_TITLE);
    let (foreign_project, _) =
        create_pair(&catalog, "Other catalog project", "Other catalog thread");
    let sibling = create_thread(&catalog, &project, "Sibling within the selected project");
    let selected = catalog.select(&project, &thread).unwrap();

    // Keep the selected authorization address reserved. Exercise the actual
    // private Axum router in-process; no CLI, socket peer or provider binary.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut prepared = prepare_selected_bound_acp_app(host(address), catalog, selected).unwrap();
    assert_eq!(prepared.project().as_str(), project);
    assert_eq!(prepared.thread().as_str(), thread);
    assert_eq!(prepared.instance().as_str(), "selected-fixture-acp");
    assert_eq!(prepared.model(), MODEL);
    let generation = prepared.generation();
    assert!(!generation.is_nil());
    let expected_cwd = prepared.cwd().to_path_buf();
    assert!(expected_cwd.is_absolute() && expected_cwd.read_dir().unwrap().next().is_none());
    let witness = prepared.activation_witness().unwrap();
    assert_eq!(prepared.generation(), generation);
    assert!(prepared.activation_witness().is_err());
    let (wire, peer) = duplex(4096);
    let (allow_reply, gate) = oneshot::channel();
    let (observed, prompt_seen) = oneshot::channel();
    let peer = tokio::spawn(synthetic_peer(
        peer,
        observed,
        Finish::Natural(gate),
        Some(expected_cwd),
    ));
    let mut handed = None;
    let (router, owner) = activate_selected_bound_acp_app(prepared, witness, wire, |access| {
        assert!(handed.replace(access).is_none());
        Ok(())
    })
    .await
    .expect("authorized selected scratch handoff");
    let access = handed.expect("explicit selected capability");
    assert_eq!(access.project.as_str(), project);
    assert_eq!(access.thread.as_str(), thread);
    assert!(access.second_command.is_none());
    assert!(access.authorization().is_sensitive());
    let owner = tokio::task::spawn_local(owner);
    let api = Api {
        address,
        router,
        access,
    };

    assert_eq!(
        api.request("GET", "/api/native-projects", None, Access::Anonymous)
            .await
            .status(),
        StatusCode::FORBIDDEN,
    );
    let catalog_view = body(
        api.request("GET", "/api/native-projects", None, Access::Exact)
            .await,
        StatusCode::OK,
    )
    .await;
    let projects = catalog_view["projects"].as_array().unwrap();
    let threads = catalog_view["threads"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(threads.len(), 1);
    assert_eq!(projects[0]["id"], project);
    assert_eq!(projects[0]["title"], PROJECT_TITLE);
    assert_eq!(threads[0]["id"], thread);
    assert_eq!(threads[0]["projectId"], project);
    assert_eq!(threads[0]["title"], THREAD_TITLE);
    assert!(!projects.iter().any(|p| p["id"] == foreign_project));
    assert!(!threads.iter().any(|t| t["id"] == sibling));
    assert_eq!(
        api.request("GET", "/api/projects", None, Access::Exact)
            .await
            .status(),
        StatusCode::NOT_FOUND,
        "selected native handoff does not opt into the original router"
    );

    let status = format!("/bound-acp/{}/status", api.access.command);
    let history = format!("/bound-acp/{}/history", api.access.command);
    let replay = json!({"commandId":api.access.command.as_str(),"text":PROMPT});
    let mismatched = json!({"commandId":sibling,"text":PROMPT});
    let absent = api.read(&status).await;
    assert_eq!(absent, json!({"phase":"unknown","text":"","turn":null}));
    assert_eq!(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(replay.clone()),
            Access::ForeignOrigin
        )
        .await
        .status(),
        StatusCode::FORBIDDEN,
    );
    assert_eq!(
        api.request("POST", "/bound-acp/send", Some(mismatched), Access::Exact)
            .await
            .status(),
        StatusCode::BAD_REQUEST,
    );
    let started = body(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(replay.clone()),
            Access::Exact,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(started["phase"], "running");
    assert!(started["turn"].is_null());
    prompt_seen.await.unwrap();
    assert_eq!(api.read(&status).await["phase"], "running");
    let pending = api.read(&history).await;
    assert!(matches!(
        pending["phase"].as_str(),
        Some("unconfirmed" | "running")
    ));
    assert_eq!(pending["turns"], json!([]));

    allow_reply.send(()).unwrap();
    let finished = loop {
        let result = api.read(&status).await;
        match result["phase"].as_str() {
            Some("completed") => break result,
            Some("running") => tokio::time::sleep(Duration::from_millis(10)).await,
            _ => panic!("expected selected scoped completion"),
        }
    };
    let turn = &finished["turn"];
    assert_eq!(finished["text"], REPLY);
    assert_eq!(turn["commandId"], api.access.command.as_str());
    assert_eq!(turn["ordinal"], 1);
    assert_eq!(turn["text"], PROMPT);
    assert_eq!(turn["reply"], REPLY);
    assert!(
        turn["completedAt"]
            .as_str()
            .is_some_and(|date| date.parse::<jiff::Timestamp>().is_ok())
    );
    let expected_history = json!({"phase":"completed","turns":[turn],"before":null});
    assert_eq!(api.read(&history).await, expected_history);
    assert_eq!(
        api.request("POST", "/bound-acp/send", Some(replay), Access::Exact)
            .await
            .status(),
        StatusCode::CONFLICT,
    );
    assert_eq!(api.read(&history).await, expected_history);
    assert_eq!(api.read("/api/native-projects").await, catalog_view);
    assert_eq!(
        api.request(
            "GET",
            &format!("/bound-acp/{sibling}/status"),
            None,
            Access::Exact
        )
        .await
        .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        api.request(
            "GET",
            &format!("/bound-acp/{}/two-turn-history", api.access.command),
            None,
            Access::Exact
        )
        .await
        .status(),
        StatusCode::NOT_FOUND,
    );

    drop(api);
    drop(listener);
    owner.await.unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn selected_exact_catalog_thread_completes_two_natural_turns_without_replay_or_stop() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(exercise_selected_two()),
    )
    .await
    .expect("selected ACP two-turn test deadline");
}

async fn exercise_selected_two() {
    let catalog = SupervisorDisposableCatalog::new().unwrap();
    let (project, thread) = create_pair(&catalog, PROJECT_TITLE, THREAD_TITLE);
    let (foreign, _) = create_pair(&catalog, "Foreign selected test project", "Foreign thread");
    let sibling = create_thread(
        &catalog,
        &project,
        "A sibling cannot be selected implicitly",
    );
    let selected = catalog.select(&project, &thread).unwrap();
    // Reserve the private loopback authority; exercise its actual router
    // in-process so the only ACP I/O is the one owned duplex connection.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut prepared = prepare_selected_bound_acp_app(host(address), catalog, selected).unwrap();
    let witness = prepared.activation_witness().unwrap();
    assert!(prepared.activation_witness().is_err());
    let expected_cwd = prepared.cwd().to_path_buf();
    let (wire, peer) = duplex(4096);
    let (first_reply, first_gate) = oneshot::channel();
    let (second_reply, second_gate) = oneshot::channel();
    let (observed_first, first_seen) = oneshot::channel();
    let (observed_second, second_seen) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let mut peer = start_selected_peer(peer, Some(expected_cwd)).await;
        let first_call = selected_prompt(&mut peer, PROMPT).await;
        observed_first.send(()).unwrap();
        first_gate.await.unwrap();
        selected_complete(&mut peer, "selected-first-pair-fixture", REPLY).await;
        let second_call = selected_prompt(&mut peer, SECOND_PROMPT).await;
        assert_ne!(first_call, second_call);
        observed_second.send(()).unwrap();
        second_gate.await.unwrap();
        selected_complete(&mut peer, "selected-second-pair-fixture", SECOND_REPLY).await;
        assert!(
            peer.read_frame().await.unwrap().is_none(),
            "a replay, unauthorized Stop, extra negotiation or other Send reached the peer"
        );
    });
    let mut handed = None;
    let (router, owner) =
        activate_selected_natural_two_slot_bound_acp_app(prepared, witness, wire, |access| {
            assert!(handed.replace(access).is_none());
            Ok(())
        })
        .await
        .expect("one trusted selected natural two-slot handoff");
    let owner = tokio::task::spawn_local(owner);
    let access = handed.expect("explicit selected capability");
    assert!(access.authorization().is_sensitive());
    assert_eq!(access.project.as_str(), project);
    assert_eq!(access.thread.as_str(), thread);
    let first = access.command.clone();
    let second = access
        .second_command
        .clone()
        .expect("issued second Send slot");
    assert_ne!(first, second);
    let api = Api {
        address,
        router,
        access,
    };

    let catalog = api.read("/api/native-projects").await;
    let projects = catalog["projects"].as_array().unwrap();
    let threads = catalog["threads"].as_array().unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(threads.len(), 1);
    assert_eq!(projects[0]["id"], project);
    assert_eq!(projects[0]["title"], PROJECT_TITLE);
    assert_ne!(projects[0]["id"], foreign);
    assert_eq!(threads[0]["id"], thread);
    assert_eq!(threads[0]["projectId"], project);
    assert_eq!(threads[0]["title"], THREAD_TITLE);
    assert_ne!(threads[0]["id"], sibling);
    let pair_path = format!("/bound-acp/{second}/two-turn-history");
    let eligible = format!("/bound-acp/{second}/eligibility");
    let first_status = format!("/bound-acp/{first}/status");
    let second_status = format!("/bound-acp/{second}/status");
    let first_stop = format!("/bound-acp/{first}/stop");
    let second_stop = format!("/bound-acp/{second}/stop");
    for path in [
        "/api/projects".to_owned(),
        format!("/api/orchestration/threads/{thread}/history"),
        format!("/api/orchestration/threads/{sibling}/history"),
        format!("/bound-acp/{sibling}/status"),
        format!("/bound-acp/{first}/two-turn-history"),
    ] {
        assert_eq!(
            api.request("GET", &path, None, Access::Exact)
                .await
                .status(),
            StatusCode::NOT_FOUND,
        );
    }
    for denied in [Access::Anonymous, Access::ForeignOrigin] {
        assert_eq!(
            api.request("GET", &pair_path, None, denied).await.status(),
            StatusCode::FORBIDDEN,
        );
    }
    let first_send = json!({"commandId":first.as_str(),"text":PROMPT});
    let second_send = json!({"commandId":second.as_str(),"text":SECOND_PROMPT});
    assert_eq!(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(json!({"commandId":sibling,"text":PROMPT})),
            Access::Exact,
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST,
    );
    assert_eq!(api.read(&eligible).await, json!({"eligible":false}));
    assert_eq!(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(second_send.clone()),
            Access::Exact
        )
        .await
        .status(),
        StatusCode::CONFLICT,
    );
    for stop in [&first_stop, &second_stop] {
        assert_eq!(
            api.request("POST", stop, None, Access::Exact)
                .await
                .status(),
            StatusCode::NOT_FOUND,
        );
    }
    let started = body(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(first_send.clone()),
            Access::Exact,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(started["phase"], "running");
    first_seen.await.unwrap();
    assert_eq!(api.read(&eligible).await, json!({"eligible":false}));
    assert_eq!(
        api.request("POST", &first_stop, None, Access::Exact)
            .await
            .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(second_send.clone()),
            Access::Exact
        )
        .await
        .status(),
        StatusCode::CONFLICT,
    );
    assert_eq!(
        api.request("GET", &pair_path, None, Access::Exact)
            .await
            .status(),
        StatusCode::CONFLICT,
    );
    first_reply.send(()).unwrap();
    let first_terminal = selected_completion(&api, &first_status).await;
    assert_selected_turn(&first_terminal["turn"], &first, 1, PROMPT, REPLY);
    assert_eq!(first_terminal["text"], REPLY);
    assert_eq!(api.read(&eligible).await, json!({"eligible":true}));
    assert_eq!(
        body(
            api.request(
                "POST",
                "/bound-acp/send",
                Some(second_send.clone()),
                Access::Exact
            )
            .await,
            StatusCode::OK,
        )
        .await,
        json!({"phase":"unconfirmed","text":"","turn":null}),
    );
    second_seen.await.unwrap();
    assert_eq!(api.read(&eligible).await, json!({"eligible":false}));
    for stop in [&first_stop, &second_stop] {
        assert_eq!(
            api.request("POST", stop, None, Access::Exact)
                .await
                .status(),
            StatusCode::NOT_FOUND,
        );
    }
    assert_eq!(
        api.request(
            "POST",
            "/bound-acp/send",
            Some(second_send.clone()),
            Access::Exact
        )
        .await
        .status(),
        StatusCode::CONFLICT,
    );
    assert_eq!(
        api.request("GET", &pair_path, None, Access::Exact)
            .await
            .status(),
        StatusCode::CONFLICT,
    );
    second_reply.send(()).unwrap();
    let second_terminal = selected_completion(&api, &second_status).await;
    assert_selected_turn(
        &second_terminal["turn"],
        &second,
        2,
        SECOND_PROMPT,
        SECOND_REPLY,
    );
    assert_eq!(second_terminal["text"], SECOND_REPLY);

    let pair = api.read(&pair_path).await;
    assert!(
        pair["snapshotSequence"]
            .as_u64()
            .is_some_and(|seq| seq > 22)
    );
    let turns = pair["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    for (index, (command, prompt, reply, terminal)) in [
        (&first, PROMPT, REPLY, &first_terminal),
        (&second, SECOND_PROMPT, SECOND_REPLY, &second_terminal),
    ]
    .into_iter()
    .enumerate()
    {
        let ordinal = index as u64 + 1;
        let turn = &turns[index];
        assert_selected_turn(turn, command, ordinal, prompt, reply);
        assert_eq!(turn["completedAt"], terminal["turn"]["completedAt"]);
        let user = intake_id(&thread, command, "message");
        let assistant = format!(
            "acp-text-reply:acp-text-turn:{}:{ordinal}",
            intake_id(&thread, command, "attempt"),
        );
        assert_eq!(turn["userMessageId"], user);
        assert_eq!(turn["assistantMessageId"], assistant);
        assert_eq!(
            turn["userItemId"],
            format!("turn-item:message:{}", user.replace(':', "%3A"))
        );
        assert_eq!(
            turn["assistantItemId"],
            format!("turn-item:message:{}", assistant.replace(':', "%3A")),
        );
        assert_eq!(turn["userItemOrdinal"], ordinal * 2 - 1);
        assert_eq!(turn["assistantItemOrdinal"], ordinal * 2);
    }
    assert_ne!(turns[0]["userMessageId"], turns[1]["userMessageId"]);
    assert_ne!(
        turns[0]["assistantMessageId"],
        turns[1]["assistantMessageId"]
    );
    for replay in [first_send, second_send] {
        assert_eq!(
            api.request("POST", "/bound-acp/send", Some(replay), Access::Exact)
                .await
                .status(),
            StatusCode::CONFLICT,
        );
    }
    assert_eq!(api.read(&pair_path).await, pair);
    assert_eq!(api.read("/api/native-projects").await, catalog);
    drop(api);
    drop(listener);
    owner.await.unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn exact_selected_second_stop_cancels_only_the_running_second_turn() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(exercise_selected_second_stop()),
    )
    .await
    .expect("selected ACP second Stop loopback deadline");
}

async fn exercise_selected_second_stop() {
    let catalog = SupervisorDisposableCatalog::new().unwrap();
    let (project, thread) = create_pair(&catalog, PROJECT_TITLE, THREAD_TITLE);
    let sibling = create_thread(&catalog, &project, "Not the selected thread");
    let selected = catalog.select(&project, &thread).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut prepared = prepare_selected_bound_acp_app(host(address), catalog, selected).unwrap();
    let witness = prepared.activation_witness().unwrap();
    let expected_cwd = prepared.cwd().to_path_buf();
    let (wire, peer) = duplex(4096);
    let (first_observed, first_seen) = oneshot::channel();
    let (finish_first, first_gate) = oneshot::channel();
    let (second_observed, second_seen) = oneshot::channel();
    let (cancel_observed, cancel_seen) = oneshot::channel();
    let (acknowledge, ack_gate) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let mut peer = start_selected_peer(peer, Some(expected_cwd)).await;
        let first_call = selected_prompt(&mut peer, PROMPT).await;
        first_observed.send(()).unwrap();
        first_gate.await.unwrap();
        selected_complete(&mut peer, "selected-untouched-first-reply", REPLY).await;
        let second_call = selected_prompt(&mut peer, SECOND_PROMPT).await;
        assert_ne!(first_call, second_call);
        second_observed.send(()).unwrap();
        let Some(Frame::Notification { method, params }) = peer.read_frame().await.unwrap() else {
            panic!("the owning selected peer must receive exactly one cancel");
        };
        assert_eq!(method, "session/cancel");
        assert_eq!(params, Some(json!({"sessionId":PEER_SESSION})));
        cancel_observed.send(()).unwrap();
        ack_gate.await.unwrap();
        selected_terminal(&mut peer, "cancelled").await;
        assert!(
            peer.read_frame().await.unwrap().is_none(),
            "denied or replayed Send/Stop must not reach the selected session"
        );
    });
    let mut handed = None;
    let (router, owner) =
        activate_selected_second_stoppable_bound_acp_app(prepared, witness, wire, |access| {
            assert!(handed.replace(access).is_none());
            Ok(())
        })
        .await
        .expect("one trusted selected second-only Stop handoff");
    let access = handed.unwrap();
    assert!(access.authorization().is_sensitive());
    assert_eq!(access.project.as_str(), project);
    assert_eq!(access.thread.as_str(), thread);
    assert_eq!(access.origin, format!("http://{address}"));
    let first = &access.command;
    let second = access
        .second_command
        .as_ref()
        .expect("preissued second slot");
    assert_ne!(first, second);

    let owner = tokio::task::spawn_local(owner);
    let (shutdown, shut) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = shut.await;
            })
            .await
            .unwrap();
    });
    let request = |method, path, payload, auth, wrong_token| {
        raw_loopback_request(
            address,
            &access.origin,
            access.authorization(),
            method,
            path,
            payload,
            auth,
            wrong_token,
        )
    };
    let first_status = format!("/bound-acp/{first}/status");
    let second_status = format!("/bound-acp/{second}/status");
    let first_history = format!("/bound-acp/{first}/history");
    let second_history = format!("/bound-acp/{second}/history");
    let first_stop = format!("/bound-acp/{first}/stop");
    let second_stop = format!("/bound-acp/{second}/stop");
    let sibling_stop = format!("/bound-acp/{sibling}/stop");
    let other_stop = format!("/bound-acp/{}/stop", identifier());
    let query_stop = format!("{second_stop}?ignored=1");
    let pair_path = format!("/bound-acp/{second}/two-turn-history");
    let catalog_path = "/api/native-projects";
    let original_history = format!("/api/orchestration/threads/{thread}/history");

    // All targets live across the test, so the request closure can be reused.
    for absent in ["/api/projects", original_history.as_str()] {
        request("GET", absent, None, Access::Exact, false)
            .await
            .assert_code(404);
    }
    let catalog_view = request("GET", catalog_path, None, Access::Exact, false)
        .await
        .json();
    let threads = catalog_view["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["id"], thread);
    assert_eq!(threads[0]["projectId"], project);
    assert_eq!(threads[0]["title"], THREAD_TITLE);
    request("POST", &second_stop, None, Access::Exact, false)
        .await
        .assert_code(409);
    let first_send = json!({"commandId":first,"text":PROMPT});
    let second_send = json!({"commandId":second,"text":SECOND_PROMPT});
    assert_eq!(
        request(
            "POST",
            "/bound-acp/send",
            Some(first_send.clone()),
            Access::Exact,
            false
        )
        .await
        .json()["phase"],
        "running",
    );
    first_seen.await.unwrap();
    request("POST", &first_stop, None, Access::Exact, false)
        .await
        .assert_code(404);
    request("POST", &second_stop, None, Access::Exact, false)
        .await
        .assert_code(409);
    finish_first.send(()).unwrap();
    let first_finished = loop {
        let result = request("GET", &first_status, None, Access::Exact, false)
            .await
            .json();
        if result["phase"] == "completed" {
            break result;
        }
        assert_eq!(result["phase"], "running");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_selected_turn(&first_finished["turn"], first, 1, PROMPT, REPLY);
    let first_saved = request("GET", &first_history, None, Access::Exact, false)
        .await
        .json();
    assert_eq!(first_saved["turns"], json!([first_finished["turn"]]));
    assert_eq!(
        request(
            "POST",
            "/bound-acp/send",
            Some(second_send.clone()),
            Access::Exact,
            false
        )
        .await
        .json(),
        json!({"phase":"unconfirmed","text":"","turn":null}),
    );
    second_seen.await.unwrap();
    loop {
        let result = request("GET", &second_status, None, Access::Exact, false)
            .await
            .json();
        if result["phase"] == "running" {
            assert_eq!(result, json!({"phase":"running","text":"","turn":null}));
            break;
        }
        assert_eq!(result, json!({"phase":"unconfirmed","text":"","turn":null}));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for denied in [&first_stop, &sibling_stop, &other_stop] {
        request("POST", denied, None, Access::Exact, false)
            .await
            .assert_code(404);
    }
    for (auth, wrong_token) in [
        (Access::Anonymous, false),
        (Access::ForeignOrigin, false),
        (Access::Exact, true),
    ] {
        request("POST", &second_stop, None, auth, wrong_token)
            .await
            .assert_code(403);
    }
    request("POST", &query_stop, None, Access::Exact, false)
        .await
        .assert_code(403);
    request(
        "POST",
        &second_stop,
        Some(json!({"commandId":second})),
        Access::Exact,
        false,
    )
    .await
    .assert_code(400);
    assert_eq!(
        request("GET", &second_status, None, Access::Exact, false)
            .await
            .json()["phase"],
        "running",
    );

    let stop = request("POST", &second_stop, None, Access::Exact, false);
    tokio::pin!(stop);
    let stopping = json!({"phase":"stopping","text":"","turn":null});
    let mut cancel_seen = cancel_seen;
    // A queued receipt may report Stopping, but the owned peer alone can
    // establish Stopped by releasing the matching terminal acknowledgement.
    let early_reply = tokio::select! {
        result = &mut cancel_seen => {
            result.unwrap();
            timeout(Duration::from_millis(25), &mut stop).await.ok()
        },
        reply = &mut stop => {
            cancel_seen.await.unwrap();
            Some(reply)
        },
    };
    if let Some(reply) = &early_reply {
        assert_eq!(reply.json(), stopping);
    }
    assert_eq!(
        request("GET", &second_status, None, Access::Exact, false)
            .await
            .json(),
        stopping,
    );
    acknowledge.send(()).unwrap();
    if early_reply.is_none() {
        assert_eq!(stop.await.json(), stopping);
    }
    let stopped = json!({"phase":"stopped","text":"","turn":null});
    loop {
        let result = request("GET", &second_status, None, Access::Exact, false)
            .await
            .json();
        if result == stopped {
            break;
        }
        assert_eq!(result, stopping);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for (path, payload) in [
        (second_stop.as_str(), None),
        ("/bound-acp/send", Some(first_send)),
        ("/bound-acp/send", Some(second_send)),
    ] {
        request("POST", path, payload, Access::Exact, false)
            .await
            .assert_code(409);
    }
    request("GET", &pair_path, None, Access::Exact, false)
        .await
        .assert_code(409);
    request("GET", &original_history, None, Access::Exact, false)
        .await
        .assert_code(404);
    assert_eq!(
        request("GET", &second_history, None, Access::Exact, false)
            .await
            .json(),
        json!({"phase":"stopped","turns":[],"before":null}),
    );
    assert_eq!(
        request("GET", &second_status, None, Access::Exact, false)
            .await
            .json(),
        stopped
    );
    assert_eq!(
        request("GET", &first_status, None, Access::Exact, false)
            .await
            .json(),
        first_finished
    );
    assert_eq!(
        request("GET", &first_history, None, Access::Exact, false)
            .await
            .json(),
        first_saved
    );
    assert_eq!(
        request("GET", catalog_path, None, Access::Exact, false)
            .await
            .json(),
        catalog_view
    );
    shutdown.send(()).unwrap();
    server.await.unwrap();
    owner.await.unwrap();
    peer.await.unwrap();
}

fn assert_selected_turn(
    turn: &Value,
    command: &CommandId,
    ordinal: u64,
    prompt: &str,
    reply: &str,
) {
    assert_eq!(turn["commandId"], command.as_str());
    assert_eq!(turn["ordinal"], ordinal);
    assert_eq!(turn["text"], prompt);
    assert_eq!(turn["reply"], reply);
    assert!(
        turn["completedAt"]
            .as_str()
            .is_some_and(|date| date.parse::<jiff::Timestamp>().is_ok())
    );
}

async fn selected_completion(api: &Api, status: &str) -> Value {
    loop {
        let current = api.read(status).await;
        match current["phase"].as_str() {
            Some("completed") => return current,
            Some("running" | "unconfirmed") => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            _ => panic!("the selected generated turn did not settle naturally"),
        }
    }
}

#[tokio::test]
async fn crossed_preparation_witness_is_refused_before_peer_input_or_handoff() {
    crossed_selected_witness(false).await;
}

#[tokio::test]
async fn crossed_two_slot_preparation_witness_never_reaches_the_injected_peer() {
    crossed_selected_witness(true).await;
}

async fn crossed_selected_witness(two_natural: bool) {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let project = identifier();
            let thread = identifier();
            let prepare = || {
                // Distinct fresh custody, deliberately identical public
                // catalog IDs and labels: labels/IDs alone are not a witness.
                let catalog = SupervisorDisposableCatalog::new().unwrap();
                catalog
                    .apply(Command::ProjectCreate {
                        command_id: identifier(),
                        project_id: project.clone(),
                        title: PROJECT_TITLE.to_owned(),
                    })
                    .unwrap();
                catalog
                    .apply(Command::ThreadCreate {
                        command_id: identifier(),
                        project_id: project.clone(),
                        thread_id: thread.clone(),
                        title: THREAD_TITLE.to_owned(),
                    })
                    .unwrap();
                let selected = catalog.select(&project, &thread).unwrap();
                prepare_selected_bound_acp_app(host(address), catalog, selected).unwrap()
            };
            let mut first = prepare();
            let second = prepare();
            assert_eq!(first.project(), second.project());
            assert_eq!(first.thread(), second.thread());
            assert_eq!(first.instance(), second.instance());
            assert_eq!(first.model(), second.model());
            assert_ne!(first.generation(), second.generation());
            assert!(first.cwd() != second.cwd());
            let first_witness = first.activation_witness().unwrap();
            let (wire, peer) = duplex(4096);
            let peer = tokio::spawn(async move {
                let (reader, writer) = split(peer);
                let mut peer = AcpTransport::new(BufReader::new(reader), writer);
                assert!(
                    peer.read_frame().await.unwrap().is_none(),
                    "crossed witness reached ACP negotiation"
                );
            });
            let refuse = |_| panic!("crossed witness produced private access");
            let attempt = if two_natural {
                activate_selected_natural_two_slot_bound_acp_app(
                    second,
                    first_witness,
                    wire,
                    refuse,
                )
                .await
            } else {
                activate_selected_bound_acp_app(second, first_witness, wire, refuse).await
            };
            assert!(attempt.is_err());
            peer.await.unwrap();
        }),
    )
    .await
    .expect("selected preparation witness rejection deadline");
}

#[tokio::test]
async fn selected_retained_completion_reopens_exact_authored_pair_after_shutdown() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(exercise_selected_retained()),
    )
    .await
    .expect("selected retained ACP reopen test deadline");
}

async fn exercise_selected_retained() {
    let catalog = SupervisorDisposableCatalog::new().unwrap();
    let (project, thread) = create_pair(&catalog, PROJECT_TITLE, THREAD_TITLE);
    let selected = catalog.select(&project, &thread).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (wire, peer) = duplex(4096);
    let (allow_reply, gate) = oneshot::channel();
    let (observed, prompt_seen) = oneshot::channel();
    let peer = tokio::spawn(synthetic_peer(peer, observed, Finish::Natural(gate), None));
    let mut handed = None;
    let (router, actor) = provision_selected_retained_bound_acp_app(
        host(address),
        catalog,
        selected,
        wire,
        |access| {
            assert!(handed.replace(access).is_none());
            Ok(())
        },
    )
    .await
    .expect("explicit selected retained handoff");
    let access = handed.expect("exact selected private capability");
    assert_eq!(access.project.as_str(), project);
    assert_eq!(access.thread.as_str(), thread);
    assert!(access.second_command.is_none());
    let command = access.command.clone();
    let owner = tokio::task::spawn_local(actor);
    let api = Api {
        address,
        router,
        access,
    };
    let status = format!("/bound-acp/{command}/status");
    let history = format!("/bound-acp/{command}/history");
    let send = json!({"commandId":command.as_str(),"text":PROMPT});
    let started = body(
        api.request("POST", "/bound-acp/send", Some(send.clone()), Access::Exact)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(started["phase"], "running");
    prompt_seen.await.unwrap();
    assert_eq!(api.read(&history).await["turns"], json!([]));
    allow_reply.send(()).unwrap();
    let completed = loop {
        let result = api.read(&status).await;
        match result["phase"].as_str() {
            Some("completed") => break result,
            Some("running") => tokio::time::sleep(Duration::from_millis(10)).await,
            _ => panic!("expected selected retained completion"),
        }
    };
    let turn = &completed["turn"];
    assert_eq!(turn["commandId"], command.as_str());
    assert_eq!(turn["ordinal"], 1);
    assert_eq!(turn["text"], PROMPT);
    assert_eq!(turn["reply"], REPLY);
    assert_eq!(
        api.read(&history).await,
        json!({"phase":"completed","turns":[turn],"before":null}),
    );
    assert_eq!(
        api.request("POST", "/bound-acp/send", Some(send), Access::Exact)
            .await
            .status(),
        StatusCode::CONFLICT,
    );
    drop(api);
    drop(listener);
    let artifact = owner
        .await
        .unwrap()
        .expect("clean selected retained artifact");
    peer.await.unwrap();

    // This is a fresh read of the cleanly retired scratch artifact, not
    // process recovery or authorization to reopen its provider.
    let wrong = CommandId::new(identifier());
    assert!(artifact.read_completed(&wrong).is_err());
    let expected_user = intake_id(&thread, &command, "message");
    let expected_assistant = format!(
        "acp-text-reply:acp-text-turn:{}:1",
        intake_id(&thread, &command, "attempt")
    );
    for _ in 0..2 {
        let transcript = artifact
            .read_completed(&command)
            .expect("selected exact readonly reopen");
        assert_eq!(transcript.project_id.as_str(), project);
        assert_eq!(transcript.thread_id.as_str(), thread);
        assert_eq!(transcript.command_id, command);
        assert_eq!(transcript.user_message_id.as_str(), expected_user);
        assert_eq!(transcript.assistant_message_id.as_str(), expected_assistant);
        assert_eq!(transcript.prompt, turn["text"].as_str().unwrap());
        assert_eq!(transcript.reply, turn["reply"].as_str().unwrap());
        assert_eq!(
            transcript.completed_at,
            turn["completedAt"].as_str().unwrap()
        );
        // Canonical creation, intake, local startup/attachment, Running,
        // and one completed ACP reply/settlement share the same stream.
        assert_eq!(transcript.snapshot_sequence, 1 + 7 + 6 + 1 + 7);
    }

    let viewer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind = viewer.local_addr().unwrap();
    let mut readonly_access = None;
    let router = provision_selected_retained_readonly(bind, artifact, command.clone(), |access| {
        assert!(readonly_access.replace(access).is_none());
        Ok(())
    })
    .expect("separate selected readonly handoff");
    let access = readonly_access.expect("selected viewer capability");
    assert!(access.authorization().is_sensitive());
    assert_eq!(access.origin, format!("http://{bind}"));
    assert_eq!(access.project.as_str(), project);
    assert_eq!(access.thread.as_str(), thread);
    assert_eq!(access.command, command);
    let (shutdown, stop) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(viewer, router)
            .with_graceful_shutdown(async {
                let _ = stop.await;
            })
            .await
    });

    let exact = format!("/api/private-retained-acp/{thread}");
    let sibling = format!("/api/private-retained-acp/{}", identifier());
    for (method, path, auth, wrong_token, status) in [
        ("GET", exact.as_str(), Access::Anonymous, false, 403),
        ("GET", exact.as_str(), Access::Exact, true, 403),
        ("GET", exact.as_str(), Access::ForeignOrigin, false, 403),
        ("GET", sibling.as_str(), Access::Exact, false, 404),
        ("POST", "/bound-acp/send", Access::Exact, false, 404),
        (
            "POST",
            "/api/auth/websocket-ticket/rpc",
            Access::Exact,
            false,
            404,
        ),
        ("GET", "/ws", Access::Exact, false, 404),
    ] {
        let reply = viewer_request(bind, &access, method, path, auth, wrong_token).await;
        assert_eq!(reply.code, status, "read-only retained viewer boundary");
        assert!(
            reply.payload.is_empty(),
            "denied route returned transcript data"
        );
    }
    let expected = json!({
        "projectId":project,"threadId":thread,"commandId":command.as_str(),
        "snapshotSequence":22,"turns":[
            {"role":"user","messageId":expected_user,"text":PROMPT},
            {"role":"assistant","messageId":expected_assistant,"text":REPLY}
        ]
    });
    for _ in 0..2 {
        let reply = viewer_request(bind, &access, "GET", &exact, Access::Exact, false).await;
        assert_eq!(reply.code, 200);
        assert!(reply.no_store);
        let view: Value =
            serde_json::from_slice(&reply.payload).expect("selected retained view JSON");
        assert_eq!(view, expected);
    }
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

struct ViewerReply {
    code: u16,
    no_store: bool,
    payload: Vec<u8>,
}

impl ViewerReply {
    fn assert_code(&self, expected: u16) {
        assert_eq!(self.code, expected);
    }

    fn json(&self) -> Value {
        self.assert_code(200);
        assert!(self.no_store);
        serde_json::from_slice(&self.payload).expect("private loopback fixture JSON")
    }
}

async fn viewer_request(
    bind: SocketAddr,
    access: &BoundAcpRetainedAccess,
    method: &str,
    path: &str,
    auth: Access,
    wrong_token: bool,
) -> ViewerReply {
    raw_loopback_request(
        bind,
        &access.origin,
        access.authorization(),
        method,
        path,
        None,
        auth,
        wrong_token,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn raw_loopback_request(
    bind: SocketAddr,
    expected_origin: &str,
    authorization: &header::HeaderValue,
    method: &str,
    path: &str,
    payload: Option<Value>,
    auth: Access,
    wrong_token: bool,
) -> ViewerReply {
    let mut socket = TcpStream::connect(bind).await.unwrap();
    let origin = if matches!(auth, Access::ForeignOrigin) {
        "http://foreign.invalid"
    } else {
        expected_origin
    };
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {bind}\r\nOrigin: {origin}\r\nConnection: close\r\n"
    )
    .into_bytes();
    if !matches!(auth, Access::Anonymous) {
        request.extend_from_slice(b"Authorization: ");
        let token_start = request.len() + "Bearer ".len();
        request.extend_from_slice(authorization.as_bytes());
        if wrong_token {
            request[token_start] = if request[token_start] == b'0' {
                b'1'
            } else {
                b'0'
            };
        }
        request.extend_from_slice(b"\r\n");
    }
    let payload = payload.map(|value| value.to_string());
    if let Some(payload) = &payload {
        request.extend_from_slice(
            format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                payload.len()
            )
            .as_bytes(),
        );
    }
    request.extend_from_slice(b"\r\n");
    if let Some(payload) = payload {
        request.extend_from_slice(payload.as_bytes());
    }
    socket.write_all(&request).await.unwrap();
    let mut reply = Vec::new();
    let limit = 32 * 1024;
    socket
        .take(limit + 1)
        .read_to_end(&mut reply)
        .await
        .unwrap();
    assert!((reply.len() as u64) <= limit);
    let split = reply
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .unwrap();
    let headers = std::str::from_utf8(&reply[..split]).unwrap();
    ViewerReply {
        code: headers
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap(),
        no_store: headers.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("cache-control")
                    && value
                        .split(',')
                        .any(|part| part.trim().eq_ignore_ascii_case("no-store"))
            })
        }),
        payload: reply.split_off(split + 4),
    }
}

fn intake_id(thread: &str, command: &CommandId, kind: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"t3-bound-acp-http-v1");
    for part in [kind, thread, command.as_str()] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("bound-acp-{kind}-{:x}", hash.finalize())
}

#[tokio::test]
async fn selected_bound_stop_requires_the_same_peer_and_leaves_no_completed_pair() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(exercise_selected_stop()),
    )
    .await
    .expect("selected ACP Stop test deadline");
}

async fn exercise_selected_stop() {
    let catalog = SupervisorDisposableCatalog::new().unwrap();
    let (project, thread) = create_pair(&catalog, PROJECT_TITLE, THREAD_TITLE);
    let sibling = create_thread(&catalog, &project, "Never cancel this sibling");
    let selected = catalog.select(&project, &thread).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (wire, peer) = duplex(4096);
    let (observed, prompt_seen) = oneshot::channel();
    let (cancel_observed, cancel_seen) = oneshot::channel();
    let (confirm_stop, terminal_gate) = oneshot::channel();
    let peer = tokio::spawn(synthetic_peer(
        peer,
        observed,
        Finish::Stopped {
            cancel_observed,
            terminal_gate,
        },
        None,
    ));
    let mut handed = None;
    let (router, owner) =
        provision_selected_bound_acp_app(host(address), catalog, selected, wire, |access| {
            assert!(handed.replace(access).is_none());
            Ok(())
        })
        .await
        .expect("authorized selected scratch handoff");
    let owner = tokio::task::spawn_local(owner);
    let api = Api {
        address,
        router,
        access: handed.unwrap(),
    };
    let catalog_view = api.read("/api/native-projects").await;
    assert_eq!(catalog_view["threads"][0]["id"], thread);
    assert_eq!(catalog_view["threads"][0]["projectId"], project);
    let status = format!("/bound-acp/{}/status", api.access.command);
    let history = format!("/bound-acp/{}/history", api.access.command);
    let stop = format!("/bound-acp/{}/stop", api.access.command);
    let send = json!({"commandId":api.access.command.as_str(),"text":PROMPT});
    let started = body(
        api.request("POST", "/bound-acp/send", Some(send.clone()), Access::Exact)
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(started["phase"], "running");
    prompt_seen.await.unwrap();
    assert_eq!(
        api.request(
            "POST",
            &format!("/bound-acp/{sibling}/stop"),
            None,
            Access::Exact
        )
        .await
        .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        api.request("POST", &stop, None, Access::ForeignOrigin)
            .await
            .status(),
        StatusCode::FORBIDDEN,
    );
    assert_eq!(api.read(&status).await["phase"], "running");
    assert_eq!(api.read(&history).await["turns"], json!([]));
    let stopping = {
        let stop_request = api.request("POST", &stop, None, Access::Exact);
        tokio::pin!(stop_request);
        tokio::select! {
            observed = cancel_seen => observed.unwrap(),
            _ = &mut stop_request => panic!("Stop completed without a correlated terminal reply"),
        }
        // Delivery of session/cancel alone cannot prove interruption.
        assert!(
            timeout(Duration::from_millis(25), &mut stop_request)
                .await
                .is_err(),
            "local Stop receipt must wait for the exact wire acknowledgement"
        );
        confirm_stop.send(()).unwrap();
        body(stop_request.await, StatusCode::OK).await
    };
    assert_eq!(stopping, json!({"phase":"stopping","text":"","turn":null}));
    let stopped = json!({"phase":"stopped","text":"","turn":null});
    loop {
        let current = api.read(&status).await;
        if current == stopped {
            break;
        }
        assert_eq!(current, stopping);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let interrupted_history = json!({"phase":"stopped","turns":[],"before":null});
    assert_eq!(api.read(&history).await, interrupted_history);
    for (path, payload) in [("/bound-acp/send", Some(send)), (stop.as_str(), None)] {
        assert_eq!(
            api.request("POST", path, payload, Access::Exact)
                .await
                .status(),
            StatusCode::CONFLICT,
        );
    }
    assert_eq!(api.read(&status).await, stopped);
    assert_eq!(api.read(&history).await, interrupted_history);
    assert_eq!(api.read("/api/native-projects").await, catalog_view);
    drop(api);
    drop(listener);
    owner.await.unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn archived_selection_does_not_open_an_injected_peer_or_issue_access() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(async {
            let catalog = SupervisorDisposableCatalog::new().unwrap();
            let (project, thread) = create_pair(&catalog, PROJECT_TITLE, THREAD_TITLE);
            let selected = catalog.select(&project, &thread).unwrap();
            catalog
                .apply(Command::ThreadArchive {
                    command_id: identifier(),
                    thread_id: thread,
                })
                .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let (wire, peer) = duplex(4096);
            let probe = tokio::spawn(async move {
                let (reader, writer) = split(peer);
                let mut peer = AcpTransport::new(BufReader::new(reader), writer);
                assert!(
                    peer.read_frame().await.unwrap().is_none(),
                    "stale selection reached provider negotiation"
                );
            });
            let attempt = provision_selected_bound_acp_app(
                host(listener.local_addr().unwrap()),
                catalog,
                selected,
                wire,
                |_| panic!("archived selection produced a private capability"),
            )
            .await;
            assert!(attempt.is_err());
            probe.await.unwrap();
        }),
    )
    .await
    .expect("selected ACP rejection test deadline");
}

fn identifier() -> String {
    Uuid::new_v4().to_string()
}

fn host(bind: SocketAddr) -> BoundAcpAppHost {
    BoundAcpAppHost {
        bind,
        instance: ProviderInstanceId::new("selected-fixture-acp"),
        model: MODEL.to_owned(),
    }
}

fn create_pair(
    catalog: &SupervisorDisposableCatalog,
    project_title: &str,
    thread_title: &str,
) -> (String, String) {
    let project = identifier();
    catalog
        .apply(Command::ProjectCreate {
            command_id: identifier(),
            project_id: project.clone(),
            title: project_title.to_owned(),
        })
        .unwrap();
    let thread = create_thread(catalog, &project, thread_title);
    (project, thread)
}

fn create_thread(catalog: &SupervisorDisposableCatalog, project: &str, title: &str) -> String {
    let thread = identifier();
    catalog
        .apply(Command::ThreadCreate {
            command_id: identifier(),
            thread_id: thread.clone(),
            project_id: project.to_owned(),
            title: title.to_owned(),
        })
        .unwrap();
    thread
}

#[derive(Clone, Copy)]
enum Access {
    Exact,
    Anonymous,
    ForeignOrigin,
}

struct Api {
    address: SocketAddr,
    router: Router,
    access: BoundAcpAppAccess,
}

impl Api {
    async fn request(
        &self,
        method: &str,
        path: &str,
        payload: Option<Value>,
        access: Access,
    ) -> Response<Body> {
        let origin = if matches!(access, Access::ForeignOrigin) {
            "http://foreign.invalid"
        } else {
            self.access.origin.as_str()
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, self.address.to_string())
            .header(header::ORIGIN, origin);
        if !matches!(access, Access::Anonymous) {
            request = request.header(header::AUTHORIZATION, self.access.authorization().clone());
        }
        let request_body = if let Some(payload) = payload {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(payload.to_string())
        } else {
            Body::empty()
        };
        self.router
            .clone()
            .oneshot(request.body(request_body).unwrap())
            .await
            .unwrap()
    }

    async fn read(&self, path: &str) -> Value {
        body(
            self.request("GET", path, None, Access::Exact).await,
            StatusCode::OK,
        )
        .await
    }
}

async fn body(response: Response<Body>, expected: StatusCode) -> Value {
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).expect("selected fixture JSON")
}

enum Finish {
    Natural(oneshot::Receiver<()>),
    Stopped {
        cancel_observed: oneshot::Sender<()>,
        terminal_gate: oneshot::Receiver<()>,
    },
}

type SelectedPeer = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

async fn start_selected_peer(stream: DuplexStream, expected_cwd: Option<PathBuf>) -> SelectedPeer {
    let (read, write) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(read), write);
    for (want, result) in [
        (
            "initialize",
            json!({"protocolVersion":2,"info":{"name":"selected-fixture","version":"1"}}),
        ),
        (
            "session/new",
            json!({"sessionId":PEER_SESSION,"configOptions":[{
                "configId":"model","name":"Selected fixture model","category":"model",
                "type":"select","currentValue":MODEL,"options":[{"value":MODEL,"name":"Selected fixture model"}]
            }]}),
        ),
    ] {
        let Some(Frame::Request {
            id,
            method,
            params: Some(params),
        }) = peer.read_frame().await.unwrap()
        else {
            panic!("missing fixture negotiation request");
        };
        assert_eq!(method, want);
        if want == "initialize" {
            assert_eq!(params["protocolVersion"], 2);
        } else {
            let cwd = std::path::Path::new(params["cwd"].as_str().unwrap());
            assert!(cwd.is_absolute() && cwd.read_dir().unwrap().next().is_none());
            if let Some(expected) = &expected_cwd {
                assert!(
                    cwd == expected.as_path(),
                    "negotiation did not receive the prepared cwd"
                );
            }
            assert_eq!(params["mcpServers"], json!([]));
        }
        peer.write_frame(&Frame::Success { id, result })
            .await
            .unwrap();
    }
    peer
}

async fn selected_prompt(peer: &mut SelectedPeer, expected: &str) -> RequestId {
    let Some(Frame::Request {
        id,
        method,
        params: Some(params),
    }) = peer.read_frame().await.unwrap()
    else {
        panic!("missing the exact selected fixture prompt");
    };
    assert_eq!(method, "session/prompt");
    assert_eq!(
        params,
        json!({"sessionId":PEER_SESSION,"prompt":[{"type":"text","text":expected}]})
    );
    peer.write_frame(&Frame::Success {
        id: id.clone(),
        result: json!({}),
    })
    .await
    .unwrap();
    id
}

async fn selected_reply(peer: &mut SelectedPeer, message_id: &str, text: &str) {
    peer.write_frame(&Frame::Notification {
        method: "session/update".to_owned(),
        params: Some(json!({"sessionId":PEER_SESSION,"update":{
            "sessionUpdate":"agent_message_chunk","messageId":message_id,
            "content":{"type":"text","text":text}
        }})),
    })
    .await
    .unwrap();
}

async fn selected_terminal(peer: &mut SelectedPeer, stop_reason: &str) {
    peer.write_frame(&Frame::Notification {
        method: "session/update".to_owned(),
        params: Some(json!({"sessionId":PEER_SESSION,"update":{
            "sessionUpdate":"state_update","state":"idle","stopReason":stop_reason
        }})),
    })
    .await
    .unwrap();
}

async fn selected_complete(peer: &mut SelectedPeer, message_id: &str, text: &str) {
    selected_reply(peer, message_id, text).await;
    selected_terminal(peer, "end_turn").await;
}

async fn synthetic_peer(
    stream: DuplexStream,
    observed: oneshot::Sender<()>,
    finish: Finish,
    expected_cwd: Option<PathBuf>,
) {
    let mut peer = start_selected_peer(stream, expected_cwd).await;
    selected_prompt(&mut peer, PROMPT).await;
    observed.send(()).unwrap();
    let stop_reason = match finish {
        Finish::Natural(gate) => {
            gate.await.unwrap();
            selected_reply(&mut peer, "selected-fixture-reply", REPLY).await;
            "end_turn"
        }
        Finish::Stopped {
            cancel_observed,
            terminal_gate,
        } => {
            let Some(Frame::Notification { method, params }) = peer.read_frame().await.unwrap()
            else {
                panic!("the exact selected peer must receive one cancel notification");
            };
            assert_eq!(method, "session/cancel");
            assert_eq!(params, Some(json!({"sessionId":PEER_SESSION})));
            cancel_observed.send(()).unwrap();
            terminal_gate.await.unwrap();
            "cancelled"
        }
    };
    selected_terminal(&mut peer, stop_reason).await;
    assert!(
        peer.read_frame().await.unwrap().is_none(),
        "duplicate Send or Stop must not reach the exact peer"
    );
}
