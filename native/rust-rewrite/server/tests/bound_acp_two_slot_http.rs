//! Real loopback/private HTTP with exactly one injected in-memory ACP V2 peer.
//! No subprocess, environment credentials, writable workspace or default app.

#![cfg(unix)]

use std::{net::SocketAddr, time::Duration};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use t3_native_server::{
    acp_transport::{AcpTransport, Frame, RequestId},
    services::orch_engine::{
        bound_acp_app_handoff::{
            BoundAcpAppAccess, BoundAcpAppHost, provision_bound_acp_app,
            provision_generated_event_shell_two_slot_history_app, provision_retained_bound_acp_app,
            provision_two_slot_bound_acp_app, provision_two_slot_stoppable_bound_acp_app,
        },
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

const MODEL: &str = "bound-two-slot-model";
const WIRE_SESSION: &str = "the-one-injected-synthetic-session";
const FIRST: &str = "First private fixture prompt";
const SECOND: &str = "Second private fixture prompt";
const FIRST_REPLY: &str = "The first exact fixture reply";
const SECOND_REPLY: &str = "The second exact fixture reply";
const MAX_HTTP: u64 = 48 * 1024;
const TEST_LIMIT: Duration = Duration::from_secs(12);

type Peer = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

#[tokio::test]
async fn explicit_two_slot_http_completes_both_turns_on_exactly_one_peer() {
    timeout(TEST_LIMIT, LocalSet::new().run_until(exercise_two_slots()))
        .await
        .expect("two-slot loopback test deadline");
}

async fn exercise_two_slots() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (wire, peer) = duplex(4096);
    let (finish_first, first_gate) = oneshot::channel();
    let (finish_second, second_gate) = oneshot::channel();
    let (seen_first, first_seen) = oneshot::channel();
    let (seen_second, second_seen) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let mut peer = startup(peer).await;
        let first = prompt(&mut peer, FIRST).await;
        seen_first.send(()).unwrap();
        first_gate.await.unwrap();
        complete(&mut peer, "private-first-reply-id", FIRST_REPLY).await;
        let second = prompt(&mut peer, SECOND).await;
        assert_ne!(
            first, second,
            "the second wire exchange needs a distinct request ID"
        );
        seen_second.send(()).unwrap();
        second_gate.await.unwrap();
        complete(&mut peer, "private-second-reply-id", SECOND_REPLY).await;
        assert!(
            peer.read_frame().await.unwrap().is_none(),
            "a replay, third Send or unsupported Stop reached the private peer",
        );
    });
    let mut handed = None;
    let (router, owner) = provision_two_slot_bound_acp_app(host(address), wire, |access| {
        assert!(handed.replace(access).is_none());
        Ok(())
    })
    .await
    .unwrap();
    let access = handed.expect("trusted handoff did not return its capability");
    assert!(access.authorization().is_sensitive());
    let second = access
        .second_command
        .as_ref()
        .expect("explicit second slot");
    assert_ne!(second, &access.command);

    let actor = tokio::task::spawn_local(owner);
    let (shutdown, server) = serve(listener, router);
    let client = Client {
        address,
        access: &access,
    };
    let first_status = format!("/bound-acp/{}/status", access.command);
    let first_stop = format!("/bound-acp/{}/stop", access.command);
    let second_status = format!("/bound-acp/{second}/status");
    let second_stop = format!("/bound-acp/{second}/stop");
    let second_history = format!("/bound-acp/{second}/history");
    let pair_path = format!("/bound-acp/{second}/two-turn-history");
    let eligibility_path = format!("/bound-acp/{second}/eligibility");

    let wrong = client.request("GET", &pair_path, None, false, None).await;
    wrong.assert_code(403);
    client
        .request(
            "GET",
            &pair_path,
            None,
            true,
            Some("http://foreign.invalid"),
        )
        .await
        .assert_code(403);
    let sibling = uuid::Uuid::new_v4();
    client
        .get(&format!("/api/orchestration/threads/{sibling}/history"))
        .await
        .assert_code(404);
    let catalog = client.get("/api/native-projects").await.json(200);
    assert_eq!(catalog["threads"].as_array().unwrap().len(), 1);
    assert_eq!(catalog["threads"][0]["id"], access.thread.as_str());

    assert_eq!(
        client.get(&eligibility_path).await.json(200),
        json!({"eligible":false})
    );
    client.send(second, SECOND).await.assert_code(409);
    client.get(&pair_path).await.assert_code(409);
    client.send(&access.command, FIRST).await.assert_code(200);
    timeout(Duration::from_secs(2), first_seen)
        .await
        .expect("first prompt on the held peer")
        .unwrap();
    client.send(second, SECOND).await.assert_code(409);
    client.get(&pair_path).await.assert_code(409);
    finish_first.send(()).unwrap();
    let first = timeout(Duration::from_secs(3), client.completed(&first_status))
        .await
        .expect("first durable result");
    assert_eq!(first["text"], FIRST_REPLY);
    assert_native_turn(&first["turn"], &access.command, 1, FIRST, FIRST_REPLY);
    client.get(&pair_path).await.assert_code(409);
    assert_eq!(
        client.get(&eligibility_path).await.json(200),
        json!({"eligible":true})
    );

    assert_eq!(
        client.send(second, SECOND).await.json(200),
        json!({"phase":"unconfirmed","text":"","turn":null})
    );
    timeout(Duration::from_secs(2), second_seen)
        .await
        .expect("second prompt on the held peer")
        .unwrap();
    let running = timeout(Duration::from_secs(3), async {
        loop {
            let reply = client.get(&second_status).await.json(200);
            if reply["phase"] == "running" {
                break reply;
            }
            assert_eq!(reply, json!({"phase":"unconfirmed","text":"","turn":null}));
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("held ordinal-two turn becomes Running");
    assert_eq!(running, json!({"phase":"running","text":"","turn":null}));
    assert_eq!(client.get(&first_status).await.json(200), first);
    assert_eq!(
        client.get(&second_history).await.json(200),
        json!({"phase":"unconfirmed","turns":[],"before":null})
    );
    assert_eq!(
        client.get(&eligibility_path).await.json(200),
        json!({"eligible":false})
    );
    client
        .request("POST", &second_stop, None, true, None)
        .await
        .assert_code(404);
    client
        .request("POST", &first_stop, None, true, None)
        .await
        .assert_code(409);
    client.send(second, SECOND).await.assert_code(409);
    client.get(&pair_path).await.assert_code(409);
    finish_second.send(()).unwrap();
    let finished = timeout(Duration::from_secs(3), client.completed(&second_status))
        .await
        .expect("second durable result");
    assert_eq!(finished["text"], SECOND_REPLY);
    assert_native_turn(&finished["turn"], second, 2, SECOND, SECOND_REPLY);

    let second_view = client.get(&second_history).await.json(200);
    assert_eq!(second_view["phase"], "completed");
    assert_eq!(second_view["turns"], json!([finished["turn"]]));
    assert_eq!(second_view.get("before"), Some(&Value::Null));
    let pairs = client.get(&pair_path).await.json(200);
    let items = pairs["turns"].as_array().expect("exact two-turn history");
    assert_eq!(items.len(), 2);
    assert_native_turn(&items[0], &access.command, 1, FIRST, FIRST_REPLY);
    assert_native_turn(&items[1], second, 2, SECOND, SECOND_REPLY);
    assert!(pairs["snapshotSequence"].as_u64().is_some_and(|n| n > 21));
    for (index, item) in items.iter().enumerate() {
        let user = item["userMessageId"]
            .as_str()
            .expect("exact source user ID");
        let assistant = item["assistantMessageId"]
            .as_str()
            .expect("exact source assistant ID");
        assert!(user.starts_with("bound-acp-message-"));
        assert!(assistant.starts_with("acp-text-reply:acp-text-turn:"));
        assert!(assistant.ends_with(&format!(":{}", index + 1)));
        assert_eq!(item["userItemOrdinal"], (index as u64) * 2 + 1);
        assert_eq!(item["assistantItemOrdinal"], (index as u64) * 2 + 2);
        assert_eq!(item["userItemId"], message_item(user));
        assert_eq!(item["assistantItemId"], message_item(assistant));
    }
    assert_ne!(items[0]["userMessageId"], items[1]["userMessageId"]);
    assert_ne!(
        items[0]["assistantMessageId"],
        items[1]["assistantMessageId"]
    );

    let third = CommandId::new(uuid::Uuid::new_v4().to_string());
    client
        .send(&third, "A third slot does not exist")
        .await
        .assert_code(400);
    client.send(&access.command, FIRST).await.assert_code(409);
    client.send(second, SECOND).await.assert_code(409);
    assert_eq!(client.get(&pair_path).await.json(200), pairs);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    actor.await.unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn explicit_second_stop_preserves_the_first_durable_turn() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(exercise_stoppable_second(true, false)),
    )
    .await
    .expect("stoppable second-slot loopback deadline");
}

#[tokio::test]
async fn explicit_second_stop_does_not_cancel_an_already_completed_second_turn() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(exercise_stoppable_second(false, false)),
    )
    .await
    .expect("completed second-slot loopback deadline");
}

#[tokio::test]
async fn generated_two_slot_original_history_releases_four_exact_items_only_when_complete() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(exercise_stoppable_second(false, true)),
    )
    .await
    .expect("generated original history loopback deadline");
}

#[tokio::test]
async fn generated_two_slot_original_history_refuses_stopped_second_turn() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(exercise_stoppable_second(true, true)),
    )
    .await
    .expect("generated original stopped history loopback deadline");
}

async fn exercise_stoppable_second(cancel: bool, original_history_opt_in: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (wire, peer) = duplex(4096);
    let (seen_second, second_seen) = oneshot::channel();
    let (seen_cancel, cancel_seen) = oneshot::channel();
    let (release_terminal, terminal_gate) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let model = if original_history_opt_in {
            "inert-dormant-model"
        } else {
            MODEL
        };
        let mut peer = startup_for_model(peer, model).await;
        let first = prompt(&mut peer, FIRST).await;
        complete(&mut peer, "private-first-reply-id", FIRST_REPLY).await;
        let second = prompt(&mut peer, SECOND).await;
        assert_ne!(first, second);
        seen_second.send(()).unwrap();
        if cancel {
            let Some(Frame::Notification { method, params }) = peer.read_frame().await.unwrap()
            else {
                panic!("expected one correlated cancellation notification");
            };
            assert_eq!(method, "session/cancel");
            assert_eq!(params, Some(json!({"sessionId":WIRE_SESSION})));
            seen_cancel.send(()).unwrap();
            terminal_gate.await.unwrap();
            peer.write_frame(&Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({"sessionId":WIRE_SESSION,"update":{
                    "sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"
                }})),
            })
            .await
            .unwrap();
        } else {
            terminal_gate.await.unwrap();
            complete(&mut peer, "private-second-reply-id", SECOND_REPLY).await;
        }
        assert!(
            peer.read_frame().await.unwrap().is_none(),
            "no extra prompt or cancellation may reach the peer",
        );
    });

    let mut handed = None;
    let deliver = |access| {
        assert!(handed.replace(access).is_none());
        Ok(())
    };
    let (router, owner) = if original_history_opt_in {
        provision_generated_event_shell_two_slot_history_app(address, wire, deliver).await
    } else {
        provision_two_slot_stoppable_bound_acp_app(host(address), wire, deliver).await
    }
    .unwrap();
    let access = handed.unwrap();
    let second = access.second_command.as_ref().unwrap();
    let actor = tokio::task::spawn_local(owner);
    let (shutdown, server) = serve(listener, router);
    let client = Client {
        address,
        access: &access,
    };
    let first_status = format!("/bound-acp/{}/status", access.command);
    let first_history = format!("/bound-acp/{}/history", access.command);
    let first_stop = format!("/bound-acp/{}/stop", access.command);
    let second_status = format!("/bound-acp/{second}/status");
    let second_history = format!("/bound-acp/{second}/history");
    let second_stop = format!("/bound-acp/{second}/stop");
    let pair_path = format!("/bound-acp/{second}/two-turn-history");
    let eligibility = format!("/bound-acp/{second}/eligibility");
    let original_thread = format!("/api/orchestration/threads/{}", access.thread);
    let original_path = format!("{original_thread}/history");
    let precompletion_cursor = cursor_query(
        &original_path,
        json!({
            "v":1, "seq":0, "st":access.thread, "si":"not-a-completed-anchor",
            "p":3, "o":4, "inclusive":true
        }),
    );
    let unavailable = if original_history_opt_in { 409 } else { 404 };
    client
        .get(&precompletion_cursor)
        .await
        .assert_code(unavailable);
    if original_history_opt_in {
        client
            .request("GET", &precompletion_cursor, None, false, None)
            .await
            .assert_code(403);
        client
            .request(
                "GET",
                &precompletion_cursor,
                None,
                true,
                Some("http://foreign.invalid"),
            )
            .await
            .assert_code(403);
        for absent in [
            "/api/projects".into(),
            original_thread,
            format!("/api/orchestration/threads/{}/transcript", access.thread),
            format!("/api/orchestration/threads/{}/bounded", access.thread),
            format!(
                "/api/orchestration/threads/{}/history",
                uuid::Uuid::new_v4()
            ),
        ] {
            client.get(&absent).await.assert_code(404);
        }
    }

    client
        .request("POST", &second_stop, None, true, None)
        .await
        .assert_code(409);
    client.send(&access.command, FIRST).await.assert_code(200);
    let first = client.completed(&first_status).await;
    client
        .get(&precompletion_cursor)
        .await
        .assert_code(unavailable);
    assert_native_turn(&first["turn"], &access.command, 1, FIRST, FIRST_REPLY);
    let history = client.get(&first_history).await.json(200);
    assert_eq!(history["turns"], json!([first["turn"]]));
    assert_eq!(
        client.send(second, SECOND).await.json(200),
        json!({"phase":"unconfirmed","text":"","turn":null})
    );
    second_seen.await.unwrap();
    loop {
        let observed = client.get(&second_status).await.json(200);
        if observed["phase"] == "running" {
            assert_eq!(observed, json!({"phase":"running","text":"","turn":null}));
            break;
        }
        assert_eq!(
            observed,
            json!({"phase":"unconfirmed","text":"","turn":null})
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    client
        .request("POST", &second_stop, None, false, None)
        .await
        .assert_code(403);
    client
        .request(
            "POST",
            &second_stop,
            None,
            true,
            Some("http://foreign.invalid"),
        )
        .await
        .assert_code(403);
    client
        .request(
            "POST",
            &format!("{second_stop}?ignored=1"),
            None,
            true,
            None,
        )
        .await
        .assert_code(403);
    client
        .request(
            "POST",
            &second_stop,
            Some(json!({"commandId":second})),
            true,
            None,
        )
        .await
        .assert_code(400);
    let sibling = CommandId::new(uuid::Uuid::new_v4().to_string());
    client
        .request(
            "POST",
            &format!("/bound-acp/{sibling}/stop"),
            None,
            true,
            None,
        )
        .await
        .assert_code(404);
    client
        .request("POST", &first_stop, None, true, None)
        .await
        .assert_code(409);
    client.get(&pair_path).await.assert_code(409);
    client
        .get(&precompletion_cursor)
        .await
        .assert_code(unavailable);

    if cancel {
        let response = client.request("POST", &second_stop, None, true, None);
        tokio::pin!(response);
        let stopping = json!({"phase":"stopping","text":"","turn":null});
        // The peer doesn't release the matching terminal until after this
        // observation. A Stop may acknowledge Stopping, never Stopped.
        let mut cancel_seen = cancel_seen;
        let early_reply = tokio::select! {
            biased;
            seen = &mut cancel_seen => {
                seen.unwrap();
                timeout(Duration::from_millis(25), &mut response).await.ok()
            },
            reply = &mut response => {
                cancel_seen.await.unwrap();
                Some(reply)
            },
        };
        let already_accepted = if let Some(reply) = early_reply {
            assert_eq!(reply.json(200), stopping);
            assert_eq!(client.get(&second_status).await.json(200), stopping);
            true
        } else {
            false
        };
        release_terminal.send(()).unwrap();
        if !already_accepted {
            assert_eq!(response.await.json(200), stopping);
        }
        loop {
            let observed = client.get(&second_status).await.json(200);
            if observed["phase"] == "stopped" {
                assert_eq!(observed, json!({"phase":"stopped","text":"","turn":null}));
                break;
            }
            assert_eq!(observed, json!({"phase":"stopping","text":"","turn":null}));
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            client.get(&second_history).await.json(200),
            json!({"phase":"stopped","turns":[],"before":null})
        );
        client.get(&pair_path).await.assert_code(409);
        client
            .get(&precompletion_cursor)
            .await
            .assert_code(unavailable);
    } else {
        release_terminal.send(()).unwrap();
        let second = client.completed(&second_status).await;
        assert_eq!(second["text"], SECOND_REPLY);
        let pair = client.get(&pair_path).await.json(200);
        if original_history_opt_in {
            assert_original_pair(&client, &original_path, &pair).await;
        } else {
            client.get(&precompletion_cursor).await.assert_code(404);
        }
        client
            .request("POST", &second_stop, None, true, None)
            .await
            .assert_code(409);
        assert_eq!(client.get(&second_status).await.json(200), second);
        assert_eq!(client.get(&pair_path).await.json(200), pair);
    }
    client
        .request("POST", &second_stop, None, true, None)
        .await
        .assert_code(409);
    client.send(second, SECOND).await.assert_code(409);
    client.send(&access.command, FIRST).await.assert_code(409);
    client
        .send(&sibling, "No third slot")
        .await
        .assert_code(400);
    assert_eq!(
        client.get(&eligibility).await.json(200),
        json!({"eligible":false})
    );
    assert_eq!(client.get(&first_status).await.json(200), first);
    assert_eq!(client.get(&first_history).await.json(200), history);

    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    actor.await.unwrap();
    peer.await.unwrap();
}

fn cursor_query(path: &str, value: Value) -> String {
    let cursor = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value).unwrap());
    format!("{path}?cursor={cursor}")
}

async fn assert_original_pair(client: &Client<'_>, path: &str, pair: &Value) {
    let turns = pair["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1]["assistantItemOrdinal"], 4);
    let sequence = pair["snapshotSequence"].as_u64().unwrap();
    let thread = client.access.thread.as_str();
    let cursor = json!({
        "v":1, "seq":sequence, "st":thread, "si":turns[1]["assistantItemId"],
        "p":3, "o":4, "inclusive":true
    });
    let inclusive = cursor_query(path, cursor.clone());
    let page = client.get(&inclusive).await.json(200);
    assert_eq!(page["snapshotSequence"], sequence);
    assert_eq!(page["nextCursor"], Value::Null);
    assert_eq!(page["hasMoreHistory"], false);
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    for (position, (key, kind, text)) in [
        ("userItemId", "user_message", FIRST),
        ("assistantItemId", "assistant_message", FIRST_REPLY),
        ("userItemId", "user_message", SECOND),
        ("assistantItemId", "assistant_message", SECOND_REPLY),
    ]
    .into_iter()
    .enumerate()
    {
        let row = &rows[position];
        let source = &turns[position / 2][key];
        assert_eq!(row["position"], position);
        assert_eq!(row["visibility"], "local");
        assert_eq!(row["sourceThreadId"], thread);
        assert_eq!(&row["sourceItemId"], source);
        assert_eq!(&row["item"]["id"], source);
        assert_eq!(row["item"]["ordinal"], position + 1);
        assert_eq!(row["item"]["type"], kind);
        assert_eq!(row["item"]["text"], text);
    }
    let mut exclusive = cursor.clone();
    exclusive["inclusive"] = json!(false);
    let page = client.get(&cursor_query(path, exclusive)).await.json(200);
    assert_eq!(page["items"], json!(rows[..3]));
    for (field, value) in [
        ("seq", json!(sequence - 1)),
        ("st", json!(uuid::Uuid::new_v4().to_string())),
        ("si", json!(turns[0]["assistantItemId"])),
        ("o", json!(3)),
    ] {
        let mut invalid = cursor.clone();
        invalid[field] = value;
        client
            .get(&cursor_query(path, invalid))
            .await
            .assert_code(400);
    }
    let suffix = &path["/api/orchestration/threads/".len()..];
    let hex = suffix.as_bytes()[0];
    let alias = format!("/api/orchestration/threads/%{hex:02X}{}", &suffix[1..]);
    client
        .get(&cursor_query(&alias, cursor))
        .await
        .assert_code(404);
}

#[tokio::test]
async fn ordinary_and_retained_scratch_handoff_do_not_enable_two_slot_routes() {
    timeout(
        TEST_LIMIT,
        LocalSet::new().run_until(async {
            for retained in [false, true] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let (wire, peer) = duplex(4096);
                let peer = tokio::spawn(async move {
                    let mut peer = startup(peer).await;
                    assert!(peer.read_frame().await.unwrap().is_none());
                });
                let mut handed = None;
                let deliver = |access| {
                    assert!(handed.replace(access).is_none());
                    Ok(())
                };
                if retained {
                    let (router, actor) =
                        provision_retained_bound_acp_app(host(address), wire, deliver)
                            .await
                            .unwrap();
                    let access = handed.expect("retained handoff");
                    let actor = tokio::task::spawn_local(actor);
                    check_single_slot(listener, router, &access).await;
                    // Untouched retained scratch may retire; it never
                    // gains a second command or a completed turn.
                    let _empty = actor
                        .await
                        .unwrap()
                        .expect("untouched scratch retires cleanly");
                } else {
                    let (router, actor) = provision_bound_acp_app(host(address), wire, deliver)
                        .await
                        .unwrap();
                    let access = handed.expect("ordinary handoff");
                    let actor = tokio::task::spawn_local(actor);
                    check_single_slot(listener, router, &access).await;
                    actor.await.unwrap();
                }
                peer.await.unwrap();
            }
        }),
    )
    .await
    .expect("one-slot isolation test deadline");
}

async fn check_single_slot(
    listener: TcpListener,
    router: axum::Router,
    access: &BoundAcpAppAccess,
) {
    assert!(access.second_command.is_none());
    let address = listener.local_addr().unwrap();
    let (shutdown, server) = serve(listener, router);
    let client = Client { address, access };
    client
        .get(&format!("/bound-acp/{}/two-turn-history", access.command))
        .await
        .assert_code(404);
    client
        .get(&format!("/bound-acp/{}/eligibility", access.command))
        .await
        .assert_code(404);
    let unissued = CommandId::new(uuid::Uuid::new_v4().to_string());
    client.send(&unissued, SECOND).await.assert_code(400);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
}

fn host(address: SocketAddr) -> BoundAcpAppHost {
    BoundAcpAppHost {
        bind: address,
        instance: ProviderInstanceId::new("private-two-slot-fixture"),
        model: MODEL.to_owned(),
    }
}

fn serve(
    listener: TcpListener,
    router: axum::Router,
) -> (
    oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let (shutdown, stop) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stop.await;
            })
            .await
    });
    (shutdown, server)
}

fn assert_native_turn(turn: &Value, command: &CommandId, ordinal: u64, prompt: &str, reply: &str) {
    assert_eq!(turn["commandId"], command.as_str());
    assert_eq!(turn["ordinal"], ordinal);
    assert_eq!(turn["text"], prompt);
    assert_eq!(turn["reply"], reply);
    assert!(
        turn["completedAt"]
            .as_str()
            .is_some_and(|stamp| stamp.parse::<jiff::Timestamp>().is_ok())
    );
}

fn message_item(message: &str) -> String {
    // IDs in this fixture consist of unreserved ASCII plus separators.
    format!("turn-item:message:{}", message.replace(':', "%3A"))
}

struct Client<'a> {
    address: SocketAddr,
    access: &'a BoundAcpAppAccess,
}

struct Reply {
    code: u16,
    no_store: bool,
    payload: Vec<u8>,
}

impl Reply {
    fn assert_code(&self, code: u16) {
        assert_eq!(self.code, code, "private HTTP status");
    }

    fn json(self, code: u16) -> Value {
        self.assert_code(code);
        assert!(self.no_store, "private history must be noncacheable");
        serde_json::from_slice(&self.payload).expect("private JSON reply")
    }
}

impl Client<'_> {
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        authenticated: bool,
        origin: Option<&str>,
    ) -> Reply {
        let mut socket = TcpStream::connect(self.address).await.unwrap();
        let payload = body.as_ref().map(Value::to_string);
        let mut bytes = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nConnection: close\r\n",
            self.address,
            origin.unwrap_or(&self.access.origin),
        )
        .into_bytes();
        if authenticated {
            bytes.extend_from_slice(b"Authorization: ");
            bytes.extend_from_slice(self.access.authorization().as_bytes());
            bytes.extend_from_slice(b"\r\n");
        }
        if let Some(payload) = &payload {
            bytes.extend_from_slice(
                format!(
                    "Content-Type: application/json\r\nContent-Length: {}\r\n",
                    payload.len()
                )
                .as_bytes(),
            );
        }
        bytes.extend_from_slice(b"\r\n");
        if let Some(payload) = payload {
            bytes.extend_from_slice(payload.as_bytes());
        }
        socket.write_all(&bytes).await.unwrap();
        let mut buffer = Vec::new();
        socket
            .take(MAX_HTTP + 1)
            .read_to_end(&mut buffer)
            .await
            .unwrap();
        assert!((buffer.len() as u64) <= MAX_HTTP);
        let index = buffer
            .windows(4)
            .position(|part| part == b"\r\n\r\n")
            .unwrap();
        let headers = std::str::from_utf8(&buffer[..index]).unwrap();
        let code = headers
            .lines()
            .next()
            .unwrap()
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let no_store = headers
            .lines()
            .any(|line| line.eq_ignore_ascii_case("cache-control: no-store"));
        Reply {
            code,
            no_store,
            payload: buffer.split_off(index + 4),
        }
    }

    async fn send(&self, command: &CommandId, text: &str) -> Reply {
        self.request(
            "POST",
            "/bound-acp/send",
            Some(json!({"commandId":command.as_str(),"text":text})),
            true,
            None,
        )
        .await
    }

    async fn get(&self, path: &str) -> Reply {
        self.request("GET", path, None, true, None).await
    }

    async fn completed(&self, path: &str) -> Value {
        loop {
            let reply = self.get(path).await.json(200);
            match reply["phase"].as_str() {
                Some("completed") => return reply,
                Some("running" | "unconfirmed") => {
                    tokio::time::sleep(Duration::from_millis(15)).await
                }
                _ => panic!("unexpected exact-command phase before completion"),
            }
        }
    }
}

async fn request_frame(peer: &mut Peer, expected: &str) -> (RequestId, Value) {
    let Some(Frame::Request {
        id,
        method,
        params: Some(params),
    }) = peer.read_frame().await.unwrap()
    else {
        panic!("expected fixture request");
    };
    assert_eq!(method, expected);
    (id, params)
}

async fn startup(stream: DuplexStream) -> Peer {
    startup_for_model(stream, MODEL).await
}

async fn startup_for_model(stream: DuplexStream, model: &str) -> Peer {
    let (read, write) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(read), write);
    let (id, init) = request_frame(&mut peer, "initialize").await;
    assert_eq!(init["protocolVersion"], 2);
    peer.write_frame(&Frame::Success {
        id,
        result: json!({"protocolVersion":2,"info":{"name":"private-http-fixture","version":"1"}}),
    })
    .await
    .unwrap();
    let (id, open) = request_frame(&mut peer, "session/new").await;
    assert!(
        open["cwd"]
            .as_str()
            .is_some_and(|cwd| std::path::Path::new(cwd).is_absolute())
    );
    assert_eq!(open["mcpServers"], json!([]));
    peer.write_frame(&Frame::Success {
        id,
        result: json!({"sessionId":WIRE_SESSION,"configOptions":[{
            "configId":"model","name":"Fixture model","category":"model",
            "type":"select","currentValue":model,
            "options":[{"value":model,"name":"Fixture model"}]
        }]}),
    })
    .await
    .unwrap();
    peer
}

async fn prompt(peer: &mut Peer, text: &str) -> RequestId {
    let (id, params) = request_frame(peer, "session/prompt").await;
    assert_eq!(
        params,
        json!({"sessionId":WIRE_SESSION,"prompt":[{"type":"text","text":text}]})
    );
    peer.write_frame(&Frame::Success {
        id: id.clone(),
        result: json!({}),
    })
    .await
    .unwrap();
    id
}

async fn complete(peer: &mut Peer, id: &str, text: &str) {
    for update in [
        json!({"sessionUpdate":"agent_message_chunk","messageId":id,"content":{"type":"text","text":text}}),
        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
    ] {
        peer.write_frame(&Frame::Notification {
            method: "session/update".into(),
            params: Some(json!({"sessionId":WIRE_SESSION,"update":update})),
        })
        .await
        .unwrap();
    }
}
