//! Process-free, bounded ACP peer for the explicitly enabled wire preview.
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

type Reader = AcpTransport<BufReader<ReadHalf<DuplexStream>>, Sink>;
type Writer = AcpTransport<BufReader<Empty>, WriteHalf<DuplexStream>>;

struct Peer {
    read: Reader,
    write: Writer,
}

#[derive(Clone, Copy)]
pub(crate) enum PreviewPromptLimit {
    One,
    #[cfg(test)]
    Two,
}

impl PreviewPromptLimit {
    fn count(self) -> usize {
        match self {
            Self::One => 1,
            #[cfg(test)]
            Self::Two => 2,
        }
    }
}

/// The owned peer is created only when the adapter first opens a session.
/// Dropping the adapter's stream ends a peer waiting for a prompt.
pub(crate) fn open_preview_peer(
    instance: ProviderInstanceId,
    model: &str,
    generation: ProtocolGeneration,
    native_session_id: &str,
) -> Adapted<AcpProviderAdapter> {
    open_preview_peer_with_limit(
        instance,
        model,
        generation,
        native_session_id,
        PreviewPromptLimit::One,
    )
}

pub(crate) fn open_preview_peer_with_limit(
    instance: ProviderInstanceId,
    model: &str,
    generation: ProtocolGeneration,
    native_session_id: &str,
    limit: PreviewPromptLimit,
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
        // The task exits when the selected prompt limit is reached or the client disconnects.
        drop(runtime.spawn(serve(peer, generation, session.clone(), limit)));
        Ok(client)
    })
}

async fn serve(
    stream: DuplexStream,
    generation: ProtocolGeneration,
    session: String,
    limit: PreviewPromptLimit,
) {
    let (read, write) = split(stream);
    let mut peer = Peer {
        read: AcpTransport::new(BufReader::new(read), sink()),
        write: AcpTransport::new(BufReader::new(empty()), write),
    };
    let Ok(Some(handshake_ids)) =
        timeout(HANDSHAKE_LIMIT, handshake(&mut peer, generation, &session)).await
    else {
        return;
    };
    let _ = serve_prompts(&mut peer, generation, &session, handshake_ids, limit).await;
}

async fn handshake(
    peer: &mut Peer,
    generation: ProtocolGeneration,
    session: &str,
) -> Option<[RequestId; 2]> {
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
    reply(&mut peer.write, initialize.clone(), hello).await?;
    let (new_session, params) = request(peer, "session/new").await?;
    if initialize == new_session || params != json!({"cwd": FIXTURE_CWD, "mcpServers": []}) {
        return None;
    }
    reply(
        &mut peer.write,
        new_session.clone(),
        json!({"sessionId": session}),
    )
    .await?;
    Some([initialize, new_session])
}

async fn serve_prompts(
    peer: &mut Peer,
    generation: ProtocolGeneration,
    session: &str,
    handshake_ids: [RequestId; 2],
    limit: PreviewPromptLimit,
) -> Option<()> {
    let mut seen = Vec::from(handshake_ids);
    let mut next_frame = peer.read.read_frame().await.ok()??;
    for ordinal in 1..=limit.count() {
        let (prompt, params) = request_frame(next_frame, "session/prompt")?;
        if seen.contains(&prompt) || !valid_prompt(&params, session) {
            return None;
        }
        seen.push(prompt.clone());
        drop(params);
        if generation == ProtocolGeneration::V2 {
            reply(&mut peer.write, prompt.clone(), json!({})).await?;
        }

        // Keep the same in-flight read alive past a natural terminal. Dropping it
        // poisons the transport, and it may already own part of the next frame.
        let pending_frame = {
            let inbound = peer.read.read_frame();
            tokio::pin!(inbound);
            let cancelled = tokio::select! {
                biased;
                frame = &mut inbound => match frame.ok()?? {
                    Frame::Notification { method, params: Some(params) }
                        if method == "session/cancel" && params == json!({"sessionId": session}) =>
                            true,
                    _ => return None,
                },
                () = sleep(REPLY_DELAY) => false,
            };
            settle_prompt(
                &mut peer.write,
                generation,
                session,
                prompt,
                ordinal,
                cancelled,
            )
            .await?;
            if ordinal == limit.count() {
                return Some(());
            }
            // A completed cancel read can be dropped and replaced. An in-flight
            // read after a natural terminal must be awaited, not replaced.
            if cancelled {
                None
            } else {
                Some(inbound.await.ok()??)
            }
        };
        next_frame = match pending_frame {
            Some(frame) => frame,
            None => peer.read.read_frame().await.ok()??,
        };
    }
    Some(())
}

async fn settle_prompt(
    write: &mut Writer,
    generation: ProtocolGeneration,
    session: &str,
    prompt: RequestId,
    ordinal: usize,
    cancelled: bool,
) -> Option<()> {
    let reason = if cancelled {
        "cancelled"
    } else {
        let mut chunk = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": WIRE_PREVIEW_REPLY}
        });
        if generation == ProtocolGeneration::V2 {
            chunk["messageId"] = if ordinal == 1 {
                json!("t3-wire-preview-reply")
            } else {
                json!("t3-wire-preview-reply-2")
            };
        }
        update(write, session, chunk).await?;
        "end_turn"
    };
    match generation {
        ProtocolGeneration::V1 => reply(write, prompt, json!({"stopReason": reason})).await,
        ProtocolGeneration::V2 => {
            update(
                write,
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
    request_frame(peer.read.read_frame().await.ok()??, expected)
}

fn request_frame(frame: Frame, expected: &str) -> Option<(RequestId, Value)> {
    match frame {
        Frame::Request {
            id,
            method,
            params: Some(params),
        } if method == expected => Some((id, params)),
        _ => None,
    }
}

async fn reply(write: &mut Writer, id: RequestId, result: Value) -> Option<()> {
    write.write_frame(&Frame::Success { id, result }).await.ok()
}

async fn update(write: &mut Writer, session: &str, update: Value) -> Option<()> {
    write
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

#[cfg(test)]
mod reuse_tests;
