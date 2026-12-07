//! An injected, process-free peer for the SQLite engine/ACP integration test.

use std::{sync::Mutex, time::Duration};

use serde_json::{Value, json};
use t3_native_server::{
    acp_provider_adapter::AcpProviderAdapter,
    acp_transport::{AcpTransport, Frame, ProtocolGeneration, RequestId},
    services::orch_engine::{ids::ProviderInstanceId, provider::AdapterError},
};
use tokio::{
    io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split},
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

pub const THREAD: &str = "wire-engine-thread";
pub const APP_SESSION: &str = "wire-engine-app-session";
pub const INSTANCE: &str = "wire-engine-acp";
pub const MODEL: &str = "fixture-model";
pub const NATIVE_SESSION: &str = "wire-engine-native-session";
pub const PROMPT: &str = "Explain the fixture ✓";
pub const REPLY: &str = "Wire engine reply ✓";

/// A malformed terminal follows the same valid prompt and chunk, ensuring
/// nothing is committed merely because the provider furnished provisional text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminal {
    Complete,
    Malformed,
}

type Transport = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

async fn request(peer: &mut Transport, expected: &str) -> (RequestId, Value) {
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

async fn reply(peer: &mut Transport, id: RequestId, result: Value) {
    peer.write_frame(&Frame::Success { id, result })
        .await
        .unwrap();
}

async fn update(peer: &mut Transport, update: Value) {
    peer.write_frame(&Frame::Notification {
        method: "session/update".into(),
        params: Some(json!({"sessionId": NATIVE_SESSION, "update": update})),
    })
    .await
    .unwrap();
}

/// Lets the test observe the cancel notification without yet providing the
/// correlated terminal evidence. In V2 the prompt ACK also precedes this gate.
pub struct StopBarrier {
    pub cancel_seen: oneshot::Receiver<()>,
    pub release_terminal: oneshot::Sender<()>,
}

struct HeldStop {
    confirmed: bool,
    cancel_seen: oneshot::Sender<()>,
    release_terminal: oneshot::Receiver<()>,
}

async fn serve(
    stream: DuplexStream,
    generation: ProtocolGeneration,
    terminal: Terminal,
    held_stop: Option<HeldStop>,
) {
    let (read, write) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(read), write);
    let (initialize, params) = request(&mut peer, "initialize").await;
    assert_eq!(params["protocolVersion"], 2);
    let hello = match generation {
        ProtocolGeneration::V1 => json!({"protocolVersion": 1}),
        ProtocolGeneration::V2 => {
            json!({"protocolVersion": 2, "info": {"name":"wire-engine-peer","version":"1"}})
        }
    };
    reply(&mut peer, initialize.clone(), hello).await;

    let (new_session, params) = request(&mut peer, "session/new").await;
    assert_ne!(initialize, new_session);
    assert_eq!(
        params,
        json!({"cwd": "/fixture-not-executed", "mcpServers": []})
    );
    reply(
        &mut peer,
        new_session.clone(),
        json!({"sessionId": NATIVE_SESSION}),
    )
    .await;

    let (prompt, params) = request(&mut peer, "session/prompt").await;
    assert_ne!(new_session, prompt);
    assert_eq!(
        params,
        json!({"sessionId": NATIVE_SESSION, "prompt": [{"type": "text", "text": PROMPT}]})
    );
    let mut chunk = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": REPLY}
    });
    if generation == ProtocolGeneration::V2 {
        // V2 completion must be bound to both the prompt ACK and this session's
        // idle notice. Nothing in the peer initiates client work.
        reply(&mut peer, prompt.clone(), json!({})).await;
        chunk["messageId"] = json!("wire-engine-peer-reply");
    }
    update(&mut peer, chunk).await;

    let reason = if let Some(stop) = held_stop {
        match peer.read_frame().await.unwrap() {
            Some(Frame::Notification {
                method,
                params: Some(params),
            }) => {
                assert_eq!(method, "session/cancel");
                assert_eq!(params, json!({"sessionId": NATIVE_SESSION}));
            }
            _ => panic!("missing or unexpected ACP cancel notification"),
        }
        stop.cancel_seen.send(()).expect("test observes cancel");
        stop.release_terminal.await.expect("test releases terminal");
        if stop.confirmed {
            "cancelled"
        } else {
            "end_turn"
        }
    } else {
        match terminal {
            Terminal::Complete => "end_turn",
            Terminal::Malformed => "fixture_invalid_stop_reason",
        }
    };
    match generation {
        ProtocolGeneration::V1 => reply(&mut peer, prompt, json!({"stopReason": reason})).await,
        ProtocolGeneration::V2 => {
            update(
                &mut peer,
                json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": reason}),
            )
            .await
        }
    }
}

pub fn spawn_peer(
    generation: ProtocolGeneration,
    behavior: Terminal,
) -> (AcpProviderAdapter, JoinHandle<()>) {
    spawn(generation, behavior, None)
}

pub fn spawn_held_stop_peer(
    generation: ProtocolGeneration,
    confirmed: bool,
) -> (AcpProviderAdapter, JoinHandle<()>, StopBarrier) {
    let (observed_tx, observed_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let (adapter, peer) = spawn(
        generation,
        Terminal::Complete,
        Some(HeldStop {
            confirmed,
            cancel_seen: observed_tx,
            release_terminal: release_rx,
        }),
    );
    (
        adapter,
        peer,
        StopBarrier {
            cancel_seen: observed_rx,
            release_terminal: release_tx,
        },
    )
}

fn spawn(
    generation: ProtocolGeneration,
    behavior: Terminal,
    held_stop: Option<HeldStop>,
) -> (AcpProviderAdapter, JoinHandle<()>) {
    let (client, peer) = duplex(4096);
    let client = Mutex::new(Some(client));
    let adapter = AcpProviderAdapter::new(
        ProviderInstanceId::new(INSTANCE),
        MODEL,
        generation,
        move || {
            client.lock().unwrap().take().ok_or_else(|| {
                AdapterError::new("FixtureReuse", "The fixture supplies exactly one stream.")
            })
        },
    )
    .unwrap();
    let peer = tokio::spawn(async move {
        timeout(
            Duration::from_secs(8),
            serve(peer, generation, behavior, held_stop),
        )
        .await
        .expect("ACP peer did not complete its one scripted exchange");
    });
    (adapter, peer)
}
