//! Process-free, one-turn ACP peer for the explicitly enabled wire preview.
//! The generated reply never incorporates the submitted prompt.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{BufReader, DuplexStream, Empty, ReadHalf, Sink, WriteHalf, duplex, empty, sink, split},
    runtime::Handle,
    time::{sleep, timeout},
};

use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    acp_text_session::MAX_TEXT_INPUT_BYTES,
    acp_transport::{AcpTransport, Frame, ProtocolGeneration, RequestId},
    services::orch_engine::{
        ids::ProviderInstanceId,
        provider::{Adapted, AdapterError},
    },
};

pub(crate) const WIRE_PREVIEW_REPLY: &str =
    "Generated ACP preview reply. No live provider was contacted.";

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(3);
const REPLY_DELAY: Duration = Duration::from_secs(2);
const FIXTURE_CWD: &str = "/fixture-not-executed";

struct Peer {
    read: AcpTransport<BufReader<ReadHalf<DuplexStream>>, Sink>,
    write: AcpTransport<BufReader<Empty>, WriteHalf<DuplexStream>>,
}

/// The owned peer is created only when the adapter first opens a session.
/// Dropping the adapter's stream ends a peer waiting for its one prompt.
pub(crate) fn open_preview_peer(
    instance: ProviderInstanceId,
    model: &str,
    generation: ProtocolGeneration,
    native_session_id: &str,
) -> Adapted<AcpProviderAdapter> {
    if native_session_id.is_empty()
        || native_session_id.len() > 128
        || !native_session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
    {
        return Err(refused());
    }
    let session = native_session_id.to_owned();
    let opened = AtomicBool::new(false);
    AcpProviderAdapter::new(instance, model, generation, move || {
        let runtime = Handle::try_current().map_err(|_| refused())?;
        if opened.swap(true, Ordering::AcqRel) {
            return Err(refused());
        }
        let (client, peer) = duplex(4096);
        // The task exits on terminal or client disconnect.
        drop(runtime.spawn(serve(peer, generation, session.clone())));
        Ok(client)
    })
}

async fn serve(stream: DuplexStream, generation: ProtocolGeneration, session: String) {
    let (read, write) = split(stream);
    // A timed-out read poisons that AcpTransport. Use independent frame
    // codecs so the terminal can still be written after the cancel window.
    let mut peer = Peer {
        read: AcpTransport::new(BufReader::new(read), sink()),
        write: AcpTransport::new(BufReader::new(empty()), write),
    };
    if !matches!(
        timeout(HANDSHAKE_LIMIT, handshake(&mut peer, generation, &session)).await,
        Ok(Some(()))
    ) {
        return;
    }
    let _ = serve_prompt(&mut peer, generation, &session).await;
}

async fn handshake(peer: &mut Peer, generation: ProtocolGeneration, session: &str) -> Option<()> {
    let (initialize, params) = request(peer, "initialize").await?;
    if params["protocolVersion"] != 2 {
        return None;
    }
    let hello = match generation {
        ProtocolGeneration::V1 => json!({"protocolVersion": 1}),
        ProtocolGeneration::V2 => {
            json!({"protocolVersion": 2, "info": {"name": "t3-wire-preview", "version": "1"}})
        }
    };
    reply(peer, initialize.clone(), hello).await?;
    let (new_session, params) = request(peer, "session/new").await?;
    if initialize == new_session || params != json!({"cwd": FIXTURE_CWD, "mcpServers": []}) {
        return None;
    }
    reply(peer, new_session, json!({"sessionId": session})).await
}

async fn serve_prompt(
    peer: &mut Peer,
    generation: ProtocolGeneration,
    session: &str,
) -> Option<()> {
    let (prompt, params) = request(peer, "session/prompt").await?;
    if !valid_prompt(&params, session) {
        return None;
    }
    drop(params);
    if generation == ProtocolGeneration::V2 {
        reply(peer, prompt.clone(), json!({})).await?;
    }
    let cancelled = tokio::select! {
        biased;
        frame = peer.read.read_frame() => match frame.ok()?? {
            Frame::Notification { method, params: Some(params) }
                if method == "session/cancel" && params == json!({"sessionId": session}) =>
                    true,
            _ => return None,
        },
        () = sleep(REPLY_DELAY) => false,
    };
    let reason = if cancelled {
        "cancelled"
    } else {
        let mut chunk = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": WIRE_PREVIEW_REPLY}
        });
        if generation == ProtocolGeneration::V2 {
            chunk["messageId"] = json!("t3-wire-preview-reply");
        }
        update(peer, session, chunk).await?;
        "end_turn"
    };
    match generation {
        ProtocolGeneration::V1 => reply(peer, prompt, json!({"stopReason": reason})).await,
        ProtocolGeneration::V2 => {
            update(
                peer,
                session,
                json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": reason}),
            )
            .await
        }
    }
}

fn valid_prompt(params: &Value, session: &str) -> bool {
    params.as_object().is_some_and(|map| map.len() == 2)
        && params["sessionId"] == session
        && params["prompt"].as_array().is_some_and(|blocks| {
            matches!(&blocks[..], [block]
            if block.as_object().is_some_and(|map| map.len() == 2)
            && block["type"] == "text"
            && block["text"].as_str().is_some_and(|s|
                s.len() <= MAX_TEXT_INPUT_BYTES && !s.trim().is_empty() && !s.contains('\0')
            ))
        })
}

async fn request(peer: &mut Peer, expected: &str) -> Option<(RequestId, Value)> {
    match peer.read.read_frame().await.ok()?? {
        Frame::Request {
            id,
            method,
            params: Some(params),
        } if method == expected => Some((id, params)),
        _ => None,
    }
}

async fn reply(peer: &mut Peer, id: RequestId, result: Value) -> Option<()> {
    peer.write
        .write_frame(&Frame::Success { id, result })
        .await
        .ok()
}

async fn update(peer: &mut Peer, session: &str, update: Value) -> Option<()> {
    peer.write
        .write_frame(&Frame::Notification {
            method: "session/update".into(),
            params: Some(json!({"sessionId": session, "update": update})),
        })
        .await
        .ok()
}

fn refused() -> AdapterError {
    AdapterError::new(
        "AcpWirePreviewUnavailable",
        "The isolated ACP preview peer is unavailable.",
    )
}
