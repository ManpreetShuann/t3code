//! Exercise the provider traits over real ACP frames with a file-free peer.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Map, Value, json};
use t3_native_server::{
    acp_provider_adapter::AcpProviderAdapter,
    acp_transport::{AcpTransport, Frame, ProtocolGeneration, RequestId},
    services::orch_engine::{
        ids::{
            EventId, NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId,
            ProviderTurnId, RunAttemptId, RunId, ThreadId, Timestamp,
        },
        ingest::{
            PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
            normalize_completed_provider_turn, normalize_interrupted_provider_turn,
            normalize_running_provider_turn,
        },
        provider::{
            AdapterError, AdapterEvent, EnsureThreadInput, InterruptInput, OpenSessionInput,
            ProviderAdapter, TurnInput,
        },
    },
};
use tokio::{
    io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split},
    sync::{broadcast, oneshot},
    time::timeout,
};

const WIRE_SESSION: &str = "fixture-peer-native-session";
const MODEL: &str = "fixture-model";
const FIRST: &str = "Explain this literal ✓";
const SECOND: &str = "Wait for Stop";
const REPLY: &str = "ACP wire reply ✓";
type Peer = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

async fn request(peer: &mut Peer, expected: &str) -> (RequestId, Value) {
    match peer.read_frame().await.unwrap() {
        Some(Frame::Request {
            id,
            method,
            params: Some(params),
        }) => {
            assert_eq!(method, expected);
            (id, params)
        }
        _ => panic!("missing or unexpected ACP request: {expected}"),
    }
}

async fn reply(peer: &mut Peer, id: RequestId, result: Value) {
    peer.write_frame(&Frame::Success { id, result })
        .await
        .unwrap();
}

async fn update(peer: &mut Peer, body: Value) {
    peer.write_frame(&Frame::Notification {
        method: "session/update".into(),
        params: Some(json!({"sessionId":WIRE_SESSION,"update":body})),
    })
    .await
    .unwrap();
}

async fn prompt(peer: &mut Peer, generation: ProtocolGeneration, text: &str) -> RequestId {
    let (id, params) = request(peer, "session/prompt").await;
    assert_eq!(params["sessionId"], WIRE_SESSION);
    assert_eq!(params["prompt"], json!([{"type":"text","text":text}]));
    if generation == ProtocolGeneration::V2 {
        reply(peer, id.clone(), json!({})).await;
    }
    id
}

async fn terminal(peer: &mut Peer, generation: ProtocolGeneration, id: RequestId, reason: &str) {
    if generation == ProtocolGeneration::V1 {
        reply(peer, id, json!({"stopReason":reason})).await;
    } else {
        update(
            peer,
            json!({"sessionUpdate":"state_update","state":"idle","stopReason":reason}),
        )
        .await;
    }
}

async fn negotiate(peer: &mut Peer, generation: ProtocolGeneration) {
    let (id, params) = request(peer, "initialize").await;
    assert_eq!(params["protocolVersion"], 2);
    let hello = if generation == ProtocolGeneration::V1 {
        json!({"protocolVersion":1})
    } else {
        json!({"protocolVersion":2,"info":{"name":"wire-fixture","version":"1"}})
    };
    reply(peer, id, hello).await;
    let (id, params) = request(peer, "session/new").await;
    assert_eq!(params["cwd"], "/fixture-not-executed");
    assert_eq!(params["mcpServers"], json!([]));
    reply(peer, id, json!({"sessionId":WIRE_SESSION})).await;
}

async fn run_peer(
    stream: DuplexStream,
    generation: ProtocolGeneration,
    text_sent: oneshot::Sender<()>,
    allow_completion: oneshot::Receiver<()>,
    stop_seen: oneshot::Sender<()>,
    allow_interruption: oneshot::Receiver<()>,
) {
    let (reader, writer) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(reader), writer);
    negotiate(&mut peer, generation).await;

    let first = prompt(&mut peer, generation, FIRST).await;
    for text in ["ACP wire ", "reply ✓"] {
        let mut chunk =
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}});
        if generation == ProtocolGeneration::V2 {
            chunk["messageId"] = json!("wire-answer-1");
        }
        update(&mut peer, chunk).await;
    }
    text_sent.send(()).unwrap();
    allow_completion.await.unwrap();
    terminal(&mut peer, generation, first.clone(), "end_turn").await;

    // Reusing the actual ACP session must issue another prompt, not initialize
    // a new peer or use the app's provider session ID as the wire session ID.
    let second = prompt(&mut peer, generation, SECOND).await;
    assert_ne!(first, second);
    let mut provisional = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"not committed"}});
    if generation == ProtocolGeneration::V2 {
        provisional["messageId"] = json!("wire-answer-2");
    }
    update(&mut peer, provisional).await;

    assert!(matches!(
        peer.read_frame().await.unwrap(),
        Some(Frame::Notification {method, params: Some(params)})
            if method == "session/cancel" && params == json!({"sessionId":WIRE_SESSION})
    ));
    stop_seen.send(()).unwrap();
    allow_interruption.await.unwrap();
    terminal(&mut peer, generation, second, "cancelled").await;
}

fn build_turn(
    thread: &ThreadId,
    instance: &ProviderInstanceId,
    model: &Map<String, Value>,
    provider_record: &Value,
    ordinal: i64,
    text: &str,
) -> TurnInput {
    let provider_id = provider_record["id"].clone();
    let mut provider_thread = provider_record.clone();
    provider_thread["status"] = json!("active");
    provider_thread["firstRunOrdinal"] = json!(1);
    provider_thread["lastRunOrdinal"] = json!(ordinal);
    TurnInput {
        thread_id: thread.clone(),
        run_id: RunId::new(format!("wire-run-{ordinal}")),
        run_ordinal: ordinal,
        provider_turn_ordinal: ordinal,
        attempt_id: RunAttemptId::new(format!("wire-attempt-{ordinal}")),
        root_node_id: NodeId::new(format!("wire-root-{ordinal}")),
        app_thread: json!({"id":thread,"providerInstanceId":instance,"activeProviderThreadId":provider_id}),
        provider_thread,
        message: json!({"messageId":format!("wire-prompt-{ordinal}"),"text":text,"attachments":[],"createdBy":"user","creationSource":"web"}),
        model_selection: model.clone(),
        runtime_policy: Map::new(),
        rest: Map::new(),
    }
}

fn assert_ingestible(
    event: &AdapterEvent,
    thread: &ThreadId,
    instance: &ProviderInstanceId,
    provider: &Value,
    ordinal: i64,
    status: &str,
) {
    let payload = &event.body["providerTurn"];
    let run = RunId::new(format!("wire-run-{ordinal}"));
    let root = NodeId::new(format!("wire-root-{ordinal}"));
    let attempt = RunAttemptId::new(format!("wire-attempt-{ordinal}"));
    let provider = ProviderThreadId::new(provider["id"].as_str().unwrap());
    let turn = ProviderTurnId::new(payload["id"].as_str().unwrap());
    let binding = TextBinding {
        thread,
        run: &run,
        node: &root,
        driver: "acp",
        instance,
        provider_thread: Some(&provider),
        provider_turn: Some(&turn),
    };
    let scope = ProviderTurnUpdateScope {
        attempt: &attempt,
        ordinal,
        native_turn_id: None,
        native_thread_id: Some(WIRE_SESSION),
        pending: PendingNativeInputCounts {
            requests: 0,
            nodes: 0,
            turn_items: 0,
        },
    };
    let at = if status == "running" {
        &payload["startedAt"]
    } else {
        &payload["completedAt"]
    };
    let stamp = ProviderTurnEventStamp {
        event_id: EventId::new(format!("wire-verified-{ordinal}-{status}")),
        raw_event_id: None,
        occurred_at: Timestamp::new(at.as_str().unwrap()),
    };
    let normalized = match status {
        "running" => normalize_running_provider_turn(binding, instance, event, scope, stamp),
        "completed" => normalize_completed_provider_turn(binding, instance, event, scope, stamp),
        "interrupted" => {
            normalize_interrupted_provider_turn(binding, instance, event, scope, stamp)
        }
        _ => unreachable!(),
    }
    .unwrap();
    assert_eq!(normalized.payload, *payload);
}

async fn event(events: &mut broadcast::Receiver<AdapterEvent>, kind: &str) -> AdapterEvent {
    let event = events.recv().await.unwrap();
    assert_eq!(event.kind.as_str(), kind);
    event
}

fn turn_fact(event: &AdapterEvent, ordinal: i64, status: &str) -> Value {
    let turn = event.body["providerTurn"].clone();
    assert_eq!(turn["ordinal"], ordinal);
    assert_eq!(turn["status"], status);
    assert_eq!(turn["runAttemptId"], format!("wire-attempt-{ordinal}"));
    assert_eq!(turn["nodeId"], format!("wire-root-{ordinal}"));
    assert_eq!(
        turn["nativeThreadRef"],
        json!({
            "driver":"acp", "nativeId":WIRE_SESSION, "strength":"strong"
        })
    );
    assert!(turn["nativeTurnRef"].is_null());
    turn
}

async fn verify_dialect(generation: ProtocolGeneration) {
    let (stream, peer) = duplex(4096);
    let stream = Mutex::new(Some(stream));
    let instance = ProviderInstanceId::new("fixture-wire-acp");
    let adapter = AcpProviderAdapter::new(instance.clone(), MODEL, generation, move || {
        stream
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| AdapterError::new("TestReuse", "Only one stream was supplied"))
    })
    .unwrap();
    assert_eq!(adapter.instance_id(), &instance);
    assert_eq!(adapter.driver(), "acp");

    let (text_sent, at_text) = oneshot::channel();
    let (complete, allow_completion) = oneshot::channel();
    let (stop_seen, at_stop) = oneshot::channel();
    let (interrupt, allow_interruption) = oneshot::channel();
    let peer = tokio::spawn(run_peer(
        peer,
        generation,
        text_sent,
        allow_completion,
        stop_seen,
        allow_interruption,
    ));

    let thread = ThreadId::new("fixture-thread");
    let app_session = ProviderSessionId::new("fixture-app-provider-session");
    let selection = json!({"instanceId":instance,"model":MODEL})
        .as_object()
        .unwrap()
        .clone();
    let session = adapter
        .open_session(OpenSessionInput {
            thread_id: thread.clone(),
            provider_session_id: app_session.clone(),
            model_selection: selection.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(session.provider_session()["id"], app_session.as_str());
    assert!(!session.can_resume_after_restart());
    let provider_record = session
        .ensure_thread(EnsureThreadInput {
            thread_id: thread.clone(),
            model_selection: selection.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(provider_record["providerSessionId"], app_session.as_str());
    assert_eq!(provider_record["nativeThreadRef"]["nativeId"], WIRE_SESSION);

    let mut events = session.subscribe();
    let first = build_turn(&thread, &instance, &selection, &provider_record, 1, FIRST);
    session.start_turn(first).await.unwrap();
    let observed = event(&mut events, "provider_turn.updated").await;
    assert_ingestible(
        &observed,
        &thread,
        &instance,
        &provider_record,
        1,
        "running",
    );
    let first_running = turn_fact(&observed, 1, "running");
    at_text.await.unwrap();
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    complete.send(()).unwrap();
    let text = event(&mut events, "message.updated").await;
    assert_eq!(text.body["message"]["text"], REPLY);
    assert_eq!(text.body["message"]["threadId"], thread.as_str());
    assert_eq!(text.body["message"]["runId"], "wire-run-1");
    assert_eq!(text.body["message"]["streaming"], false);
    let observed = event(&mut events, "provider_turn.updated").await;
    assert_ingestible(
        &observed,
        &thread,
        &instance,
        &provider_record,
        1,
        "completed",
    );
    let first_done = turn_fact(&observed, 1, "completed");
    assert_eq!(first_done["id"], first_running["id"]);
    let first_terminal = event(&mut events, "turn.terminal").await;
    assert_eq!(first_terminal.body["providerTurnId"], first_running["id"]);
    assert_eq!(first_terminal.body["runOrdinal"], 1);
    assert_eq!(first_terminal.body["status"], "completed");
    assert_eq!(
        first_terminal.body["providerThreadId"],
        provider_record["id"]
    );
    assert_eq!(first_terminal.body["threadDisposition"], "reusable");

    let second = build_turn(&thread, &instance, &selection, &provider_record, 2, SECOND);
    let second_provider = second.provider_thread.clone();
    session.start_turn(second).await.unwrap();
    let second_running = turn_fact(
        &event(&mut events, "provider_turn.updated").await,
        2,
        "running",
    );
    assert_ne!(first_running["id"], second_running["id"]);
    assert!(
        session
            .interrupt_turn(InterruptInput {
                provider_thread: second_provider.clone(),
                provider_turn_id: ProviderTurnId::new(first_running["id"].as_str().unwrap()),
                rest: Map::new(),
            })
            .await
            .is_err()
    );

    let stopping = Arc::clone(&session);
    let second_id = ProviderTurnId::new(second_running["id"].as_str().unwrap());
    let stop = tokio::spawn(async move {
        stopping
            .interrupt_turn(InterruptInput {
                provider_thread: second_provider,
                provider_turn_id: second_id,
                rest: Map::new(),
            })
            .await
    });
    at_stop.await.unwrap();
    assert!(!stop.is_finished());
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    interrupt.send(()).unwrap();
    stop.await.unwrap().unwrap();
    let observed = event(&mut events, "provider_turn.updated").await;
    assert_ingestible(
        &observed,
        &thread,
        &instance,
        &provider_record,
        2,
        "interrupted",
    );
    let second_done = turn_fact(&observed, 2, "interrupted");
    assert_eq!(second_done["id"], second_running["id"]);
    let second_terminal = event(&mut events, "turn.terminal").await;
    assert_eq!(second_terminal.body["providerTurnId"], second_running["id"]);
    assert_eq!(second_terminal.body["runOrdinal"], 2);
    assert_eq!(second_terminal.body["status"], "interrupted");
    assert_eq!(
        second_terminal.body["providerThreadId"],
        provider_record["id"]
    );
    assert_eq!(second_terminal.body["threadDisposition"], "reusable");
    peer.await.unwrap();
}

#[tokio::test]
async fn real_acp_v1_and_v2_frames_drive_exact_provider_turns() {
    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        timeout(Duration::from_secs(8), verify_dialect(generation))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn local_running_is_not_peer_acceptance_in_either_acp_dialect() {
    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        timeout(Duration::from_secs(8), async {
            // The peer stops reading after session/new. A one-byte pipe
            // cannot hold a complete newline-delimited prompt frame.
            let (stream, peer) = duplex(1);
            let stream = Mutex::new(Some(stream));
            let instance = ProviderInstanceId::new("fixture-wire-admission");
            let adapter =
                AcpProviderAdapter::new(instance.clone(), MODEL, generation, move || {
                    stream.lock().unwrap().take().ok_or_else(|| {
                        AdapterError::new("TestReuse", "Only one stream was supplied")
                    })
                })
                .unwrap();
            let (drop_peer, disconnect) = oneshot::channel();
            let peer = tokio::spawn(async move {
                let (reader, writer) = split(peer);
                let mut peer = AcpTransport::new(BufReader::new(reader), writer);
                negotiate(&mut peer, generation).await;
                disconnect.await.unwrap();
                drop(peer);
            });
            let thread = ThreadId::new("fixture-thread");
            let selection = json!({"instanceId":instance,"model":MODEL})
                .as_object()
                .unwrap()
                .clone();
            let session = adapter
                .open_session(OpenSessionInput {
                    thread_id: thread.clone(),
                    provider_session_id: ProviderSessionId::new("fixture-app-provider-session"),
                    model_selection: selection.clone(),
                    runtime_policy: Map::new(),
                    rest: Map::new(),
                })
                .await
                .unwrap();
            let record = session
                .ensure_thread(EnsureThreadInput {
                    thread_id: thread.clone(),
                    model_selection: selection.clone(),
                    runtime_policy: Map::new(),
                    rest: Map::new(),
                })
                .await
                .unwrap();
            let mut events = session.subscribe();
            session
                .start_turn(build_turn(
                    &thread, &instance, &selection, &record, 1, FIRST,
                ))
                .await
                .unwrap();
            let observed = event(&mut events, "provider_turn.updated").await;
            assert_ingestible(&observed, &thread, &instance, &record, 1, "running");
            let running = turn_fact(&observed, 1, "running");
            assert!(matches!(
                events.try_recv(),
                Err(broadcast::error::TryRecvError::Empty)
            ));

            drop_peer.send(()).unwrap();
            peer.await.unwrap();
            let failed = event(&mut events, "turn.terminal").await;
            assert_eq!(failed.body["providerTurnId"], running["id"]);
            assert_eq!(failed.body["status"], "failed");
            assert_eq!(failed.body["threadDisposition"], "broken");
            assert!(!session.can_resume_after_restart());
        })
        .await
        .expect("gated ACP admission/disconnect must settle");
    }
}

#[tokio::test]
async fn unsolicited_permission_callback_fails_closed_without_peer_data() {
    timeout(Duration::from_secs(8), async {
        let (stream, peer) = duplex(4096);
        let generation = ProtocolGeneration::V2;
        let instance = ProviderInstanceId::new("fixture-wire-permission");
        let stream = Mutex::new(Some(stream));
        let adapter = AcpProviderAdapter::new(instance.clone(), MODEL, generation, move || {
            stream.lock().unwrap().take().ok_or_else(|| AdapterError::new("TestReuse", "Only one stream was supplied"))
        }).unwrap();
        let peer = tokio::spawn(async move {
            let (reader, writer) = split(peer);
            let mut peer = AcpTransport::new(BufReader::new(reader), writer);
            negotiate(&mut peer, generation).await;
            prompt(&mut peer, generation, FIRST).await;
            peer.write_frame(&Frame::Request {
                method: "session/request_permission".into(),
                id: RequestId::String("fixture-permission".into()),
                params: Some(json!({"sessionId":WIRE_SESSION,"toolCall":{"toolCallId":"fixture-call","title":"fixture-peer-private-marker"},"options":[]})),
            }).await.unwrap();
            assert!(peer.read_frame().await.unwrap().is_none());
        });
        let thread = ThreadId::new("fixture-thread");
        let selection = json!({"instanceId":instance,"model":MODEL}).as_object().unwrap().clone();
        let session = adapter.open_session(OpenSessionInput {
            thread_id: thread.clone(),
            provider_session_id: ProviderSessionId::new("fixture-app-provider-session"),
            model_selection: selection.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        }).await.unwrap();
        let provider_record = session.ensure_thread(EnsureThreadInput {
            thread_id: thread.clone(),
            model_selection: selection.clone(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        }).await.unwrap();
        let mut events = session.subscribe();
        session.start_turn(build_turn(&thread, &instance, &selection, &provider_record, 1, FIRST)).await.unwrap();
        let running = turn_fact(&event(&mut events, "provider_turn.updated").await, 1, "running");
        let failed = event(&mut events, "turn.terminal").await;
        assert_eq!(failed.body["providerTurnId"], running["id"]);
        assert_eq!(failed.body["status"], "failed");
        assert_eq!(failed.body["threadDisposition"], "broken");
        assert!(!Value::Object(failed.body).to_string().contains("fixture-peer-private-marker"));
        peer.await.unwrap();
    }).await.unwrap();
}
