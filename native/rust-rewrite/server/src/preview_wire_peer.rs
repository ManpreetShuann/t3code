//! Process-free, bounded ACP peer for the explicitly enabled wire preview.
//! The generated reply never incorporates the submitted prompt.

#[cfg(test)]
use std::sync::{Arc, atomic::AtomicUsize};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    io::{BufReader, DuplexStream, Empty, ReadHalf, Sink, WriteHalf, duplex, empty, sink, split},
    runtime::Handle,
    time::{Instant, sleep, sleep_until, timeout},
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
pub(crate) const WIRE_PREVIEW_STAGED_PREFIX: &str = "Generated ACP preview reply.";

const HANDSHAKE_LIMIT: Duration = Duration::from_secs(3);
const FINAL_CLOSE_LIMIT: Duration = Duration::from_secs(12);
const REPLY_DELAY: Duration = Duration::from_secs(2);
const PLAN_STEP_DELAY: Duration = Duration::from_millis(750);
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
    Two,
}

impl PreviewPromptLimit {
    fn count(self) -> usize {
        match self {
            Self::One => 1,
            Self::Two => 2,
        }
    }
}

/// Only explicit staged peers preview text before settlement. The optional
/// test-only held script applies just to the second prompt.
#[derive(Clone)]
struct PeerScript {
    limit: PreviewPromptLimit,
    staged: bool,
    plan: bool,
    #[cfg(test)]
    held_second: Option<HeldSecondScript>,
    #[cfg(test)]
    observed_close: Option<(Arc<AtomicUsize>, ObservedCloseOutcome)>,
}

impl PeerScript {
    fn stock(limit: PreviewPromptLimit) -> Self {
        Self {
            limit,
            staged: false,
            plan: false,
            #[cfg(test)]
            held_second: None,
            #[cfg(test)]
            observed_close: None,
        }
    }

    fn with_plan(limit: PreviewPromptLimit) -> Self {
        Self {
            staged: true,
            plan: true,
            ..Self::stock(limit)
        }
    }

    async fn wait_natural(&self, _ordinal: usize) -> Option<()> {
        #[cfg(test)]
        if let Some(held) = self.second(_ordinal) {
            return if held.cancel == SecondPromptCancel::LateEndTurn {
                // In this scenario EndTurn cannot happen until the exact
                // cancellation has arrived and the test releases it.
                timeout(HELD_PROMPT_LIMIT, held.started.closed())
                    .await
                    .ok()?;
                None
            } else {
                held.wait_release().await
            };
        }
        sleep(REPLY_DELAY).await;
        Some(())
    }

    #[cfg(test)]
    fn second(&self, ordinal: usize) -> Option<&HeldSecondScript> {
        self.held_second.as_ref().filter(|_| ordinal == 2)
    }
}

#[cfg(test)]
const HELD_PROMPT_LIMIT: Duration = Duration::from_secs(8);

#[cfg(test)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum SecondPromptCancel {
    Confirm,
    LateEndTurn,
}

#[cfg(test)]
#[derive(Clone)]
struct HeldSecondScript {
    cancel: SecondPromptCancel,
    started: tokio::sync::watch::Sender<bool>,
    observed_cancel: tokio::sync::watch::Sender<bool>,
    released: tokio::sync::watch::Receiver<bool>,
}

#[cfg(test)]
impl HeldSecondScript {
    async fn wait_release(&self) -> Option<()> {
        let mut released = self.released.clone();
        timeout(HELD_PROMPT_LIMIT, released.wait_for(|ready| *ready))
            .await
            .ok()?
            .ok()?;
        Some(())
    }
}

/// Only fixture synchronization; no session data, IDs or frames escape.
#[cfg(test)]
pub(crate) struct HeldSecondPrompt {
    cancel: SecondPromptCancel,
    started: tokio::sync::watch::Receiver<bool>,
    observed_cancel: tokio::sync::watch::Receiver<bool>,
    release: tokio::sync::watch::Sender<bool>,
}

#[cfg(test)]
impl HeldSecondPrompt {
    pub(crate) async fn wait_started(&mut self) -> Adapted<()> {
        Self::wait(&mut self.started).await
    }

    pub(crate) async fn wait_cancel(&mut self) -> Adapted<()> {
        Self::wait(&mut self.observed_cancel).await
    }

    async fn wait(receiver: &mut tokio::sync::watch::Receiver<bool>) -> Adapted<()> {
        timeout(HELD_PROMPT_LIMIT, receiver.wait_for(|ready| *ready))
            .await
            .map_err(|_| refused())?
            .map_err(|_| refused())?;
        Ok(())
    }

    pub(crate) fn release_natural(&self) -> Adapted<()> {
        if !*self.started.borrow()
            || (self.cancel == SecondPromptCancel::LateEndTurn && !*self.observed_cancel.borrow())
        {
            return Err(refused());
        }
        self.release.send(true).map_err(|_| refused())
    }
}

#[cfg(test)]
pub(crate) fn open_preview_peer_with_held_second(
    instance: ProviderInstanceId,
    model: &str,
    generation: ProtocolGeneration,
    native_session_id: &str,
    cancel: SecondPromptCancel,
) -> Adapted<(AcpProviderAdapter, HeldSecondPrompt)> {
    let (release, released) = tokio::sync::watch::channel(false);
    let (started_tx, started) = tokio::sync::watch::channel(false);
    let (cancel_tx, observed_cancel) = tokio::sync::watch::channel(false);
    let script = PeerScript {
        limit: PreviewPromptLimit::Two,
        staged: false,
        plan: false,
        held_second: Some(HeldSecondScript {
            cancel,
            started: started_tx,
            observed_cancel: cancel_tx,
            released,
        }),
        observed_close: None,
    };
    let adapter =
        open_preview_peer_with_script(instance, model, generation, native_session_id, script)?;
    Ok((
        adapter,
        HeldSecondPrompt {
            cancel,
            started,
            observed_cancel,
            release,
        },
    ))
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) enum ObservedCloseOutcome {
    Acknowledge,
    Reject,
}

#[cfg(test)]
pub(crate) fn open_preview_peer_with_observed_close(
    instance: ProviderInstanceId,
    model: &str,
    generation: ProtocolGeneration,
    native_session_id: &str,
    limit: PreviewPromptLimit,
    outcome: ObservedCloseOutcome,
) -> Adapted<(AcpProviderAdapter, Arc<AtomicUsize>)> {
    let count = Arc::new(AtomicUsize::new(0));
    let script = PeerScript {
        observed_close: Some((Arc::clone(&count), outcome)),
        ..PeerScript::stock(limit)
    };
    let adapter =
        open_preview_peer_with_script(instance, model, generation, native_session_id, script)?;
    Ok((adapter, count))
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
    open_preview_peer_with_script(
        instance,
        model,
        generation,
        native_session_id,
        PeerScript::stock(limit),
    )
}

/// Process-free opt-in; stock preview peers never emit a preterminal chunk.
pub(crate) fn open_preview_peer_with_staged_limit(
    instance: ProviderInstanceId,
    model: &str,
    generation: ProtocolGeneration,
    native_session_id: &str,
    limit: PreviewPromptLimit,
) -> Adapted<AcpProviderAdapter> {
    let script = PeerScript {
        staged: true,
        ..PeerScript::stock(limit)
    };
    open_preview_peer_with_script(instance, model, generation, native_session_id, script)
}

/// Synthetic text and inert plan snapshots only. This peer never invokes a tool.
pub(crate) fn open_preview_peer_with_plan_limit(
    instance: ProviderInstanceId,
    model: &str,
    generation: ProtocolGeneration,
    native_session_id: &str,
    limit: PreviewPromptLimit,
) -> Adapted<AcpProviderAdapter> {
    open_preview_peer_with_script(
        instance,
        model,
        generation,
        native_session_id,
        PeerScript::with_plan(limit),
    )
}

fn open_preview_peer_with_script(
    instance: ProviderInstanceId,
    model: &str,
    generation: ProtocolGeneration,
    native_session_id: &str,
    script: PeerScript,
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
        // After the selected prompt limit, wait only briefly for cleanup.
        // Client disconnects end the peer in every receive state.
        drop(runtime.spawn(serve(peer, generation, session.clone(), script.clone())));
        Ok(client)
    })
}

async fn serve(
    stream: DuplexStream,
    generation: ProtocolGeneration,
    session: String,
    script: PeerScript,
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
    let _ = serve_prompts(&mut peer, generation, &session, handshake_ids, script).await;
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
        ProtocolGeneration::V1 => json!({
            "protocolVersion": 1,
            "agentCapabilities": {"sessionCapabilities": {"close": {}}}
        }),
        ProtocolGeneration::V2 => {
            json!({
                "protocolVersion": 2, "info": {"name": "t3-wire-preview", "version": "1"},
                "capabilities": {"session": {}}
            })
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
    script: PeerScript,
) -> Option<()> {
    let mut seen = Vec::from(handshake_ids);
    let mut next_frame = peer.read.read_frame().await.ok()??;
    let prompt_limit = script.limit.count();
    for ordinal in 1..=prompt_limit + 1 {
        if let Frame::Request { method, .. } = &next_frame
            && method == "session/close"
        {
            let (id, params) = request_frame(next_frame, "session/close")?;
            if ordinal == 1 || seen.contains(&id) || params != json!({"sessionId": session}) {
                return None;
            }
            #[cfg(test)]
            if let Some((count, outcome)) = script.observed_close.as_ref() {
                count.fetch_add(1, Ordering::AcqRel);
                if matches!(outcome, ObservedCloseOutcome::Reject) {
                    return None;
                }
            }
            return reply(&mut peer.write, id, json!({})).await;
        }
        if ordinal > prompt_limit {
            // A completed fixture does not admit an extra prompt or other work.
            return None;
        }
        let (prompt, params) = request_frame(next_frame, "session/prompt")?;
        if seen.contains(&prompt) || !valid_prompt(&params, session) {
            return None;
        }
        seen.push(prompt.clone());
        drop(params);
        if generation == ProtocolGeneration::V2 {
            reply(&mut peer.write, prompt.clone(), json!({})).await?;
        }

        let natural_reply = if script.staged {
            let remainder = WIRE_PREVIEW_REPLY.strip_prefix(WIRE_PREVIEW_STAGED_PREFIX)?;
            send_chunk(
                &mut peer.write,
                generation,
                session,
                ordinal,
                WIRE_PREVIEW_STAGED_PREFIX,
            )
            .await?;
            remainder
        } else {
            WIRE_PREVIEW_REPLY
        };
        if script.plan {
            send_plan(&mut peer.write, generation, session, ordinal, false).await?;
        }
        #[cfg(test)]
        if let Some(held) = script.second(ordinal) {
            held.started.send(true).ok()?;
        }

        // Keep the same in-flight read alive past a natural terminal. Dropping it
        // poisons the transport, and it may already own part of the next frame.
        let pending_frame = {
            let inbound = peer.read.read_frame();
            tokio::pin!(inbound);
            let received_cancel = if script.plan {
                let started = Instant::now();
                let stopped_early = tokio::select! {
                    biased;
                    frame = &mut inbound => { exact_cancel(frame.ok()??, session)?; true },
                    () = sleep_until(started + PLAN_STEP_DELAY) => false,
                };
                if stopped_early {
                    true
                } else {
                    send_plan(&mut peer.write, generation, session, ordinal, true).await?;
                    tokio::select! {
                        biased;
                        frame = &mut inbound => { exact_cancel(frame.ok()??, session)?; true },
                        () = sleep_until(started + REPLY_DELAY) => false,
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    frame = &mut inbound => { exact_cancel(frame.ok()??, session)?; true },
                    release = script.wait_natural(ordinal) => { release?; false },
                }
            };
            #[cfg(not(test))]
            let cancelled = received_cancel;
            #[cfg(test)]
            let cancelled = match (received_cancel, script.second(ordinal)) {
                (true, Some(held)) => {
                    held.observed_cancel.send(true).ok()?;
                    if held.cancel == SecondPromptCancel::LateEndTurn {
                        held.wait_release().await?;
                        false
                    } else {
                        true
                    }
                }
                (other, _) => other,
            };
            settle_prompt(
                &mut peer.write,
                generation,
                session,
                prompt,
                ordinal,
                (!cancelled).then_some(natural_reply),
            )
            .await?;
            // A completed cancel read can be dropped and replaced. An in-flight
            // read after a natural terminal must be awaited, not replaced.
            if received_cancel {
                None
            } else if ordinal == prompt_limit {
                Some(timeout(FINAL_CLOSE_LIMIT, inbound).await.ok()?.ok()??)
            } else {
                Some(inbound.await.ok()??)
            }
        };
        next_frame = match pending_frame {
            Some(frame) => frame,
            None if ordinal == prompt_limit => timeout(FINAL_CLOSE_LIMIT, peer.read.read_frame())
                .await
                .ok()?
                .ok()??,
            None => peer.read.read_frame().await.ok()??,
        };
    }
    Some(())
}

fn exact_cancel(frame: Frame, session: &str) -> Option<()> {
    match frame {
        Frame::Notification {
            method,
            params: Some(params),
        } if method == "session/cancel" && params == json!({"sessionId": session}) => Some(()),
        _ => None,
    }
}

pub(crate) const fn staged_plan_id(ordinal: usize) -> &'static str {
    if ordinal == 1 {
        "t3-wire-preview-plan"
    } else {
        "t3-wire-preview-plan-2"
    }
}

async fn send_plan(
    write: &mut Writer,
    generation: ProtocolGeneration,
    session: &str,
    ordinal: usize,
    completed: bool,
) -> Option<()> {
    let entries = json!([
        {
            "content": "Read synthetic preview context",
            "priority": "medium",
            "status": if completed { "completed" } else { "in_progress" },
        },
        {
            "content": "Prepare the generated reply",
            "priority": "medium",
            "status": if completed { "completed" } else { "pending" },
        },
    ]);
    let plan = match generation {
        ProtocolGeneration::V1 => json!({"sessionUpdate":"plan","entries":entries}),
        ProtocolGeneration::V2 => json!({
            "sessionUpdate":"plan_update",
            "plan":{"type":"items","planId":staged_plan_id(ordinal),"entries":entries},
        }),
    };
    update(write, session, plan).await
}

async fn settle_prompt(
    write: &mut Writer,
    generation: ProtocolGeneration,
    session: &str,
    prompt: RequestId,
    ordinal: usize,
    natural_reply: Option<&str>,
) -> Option<()> {
    let reason = if let Some(text) = natural_reply {
        send_chunk(write, generation, session, ordinal, text).await?;
        "end_turn"
    } else {
        "cancelled"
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

pub(crate) const fn staged_reply_id(ordinal: usize) -> &'static str {
    if ordinal == 1 {
        "t3-wire-preview-reply"
    } else {
        "t3-wire-preview-reply-2"
    }
}

async fn send_chunk(
    write: &mut Writer,
    generation: ProtocolGeneration,
    session: &str,
    ordinal: usize,
    text: &str,
) -> Option<()> {
    let mut chunk = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": text}
    });
    if generation == ProtocolGeneration::V2 {
        chunk["messageId"] = json!(staged_reply_id(ordinal));
    }
    update(write, session, chunk).await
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
