//! In-memory ACP peer for the opt-in synthetic thread. No agent process,
//! configured provider, filesystem access, external services or callbacks.

use std::{future::Future, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader, duplex, empty, sink, split},
    time::sleep,
};

use crate::acp_transport::{
    AcpTransport, ClientInfo, FIRST_TYPED_REQUEST_ID, Frame, PromptStopReason, RequestId,
    TransportError,
};

const SESSION: &str = "deterministic-acp-fixture";
const MESSAGE: &str = "fixture-text-response";
const CHUNK_PAUSE: Duration = Duration::from_millis(160);

/// Exercise the same bounded ACP v2 client and cancellation exchange used by
/// the transport tests. The only output is a fixed prefix and literal text.
pub async fn run_fixture_turn(
    text: &str,
    cancel: impl Future<Output = ()> + Send,
    mut on_chunk: impl FnMut(&str) + Send,
) -> Result<PromptStopReason, TransportError> {
    let (client, peer) = duplex(4096);
    let (read, write) = split(client);
    let mut client = AcpTransport::new(BufReader::new(read), write);
    let next_id = |offset: u64| RequestId::Number((FIRST_TYPED_REQUEST_ID + offset).into());
    let cwd = if cfg!(windows) {
        r"C:\t3-acp-fixture"
    } else {
        "/t3-acp-fixture"
    };
    let client_turn = async {
        client
            .initialize(
                next_id(0),
                &ClientInfo {
                    name: "t3-code".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    title: None,
                },
            )
            .await?;
        let session = client.new_session(next_id(1), cwd).await?;
        client
            .prompt_text_cancellable(next_id(2), &session.session_id, text, cancel, |chunk, _| {
                on_chunk(chunk);
            })
            .await
    };

    let (stop, ()) = tokio::try_join!(client_turn, fixture_peer(peer))?;
    Ok(stop)
}

async fn fixture_peer(duplex: impl AsyncRead + AsyncWrite + Unpin) -> Result<(), TransportError> {
    let (read, write) = split(duplex);
    // Separate peer reader and writer so one read can stay pending across
    // chunk deadlines. Dropping a partially polled transport read poisons it.
    let mut reader = AcpTransport::new(BufReader::new(read), sink());
    let mut writer = AcpTransport::new(BufReader::new(empty()), write);
    let (id, params) = expect_request(&mut reader, "initialize").await?;
    if params.get("protocolVersion") != Some(&json!(2)) {
        return Err(TransportError::UnsupportedProtocol);
    }
    writer
        .write_frame(&Frame::Success {
            id,
            result: json!({
                "protocolVersion": 2,
                "info": {"name": "t3-local-fixture", "version": "1"}
            }),
        })
        .await?;
    let (id, params) = expect_request(&mut reader, "session/new").await?;
    if params.get("mcpServers") != Some(&json!([])) {
        return Err(TransportError::InvalidSessionRequest);
    }
    writer
        .write_frame(&Frame::Success {
            id,
            result: json!({"sessionId": SESSION}),
        })
        .await?;
    let (id, params) = expect_request(&mut reader, "session/prompt").await?;
    let prompt = params["prompt"]
        .as_array()
        .filter(|values| values.len() == 1 && values[0]["type"] == "text")
        .and_then(|values| values[0]["text"].as_str())
        .filter(|_| params["sessionId"] == SESSION)
        .ok_or(TransportError::InvalidPromptRequest)?;
    writer
        .write_frame(&Frame::Success {
            id,
            result: json!({}),
        })
        .await?;
    write_chunk(&mut writer, "ACP fixture: ").await?;

    let wait_cancel = expect_cancel(&mut reader);
    tokio::pin!(wait_cancel);
    let stop_reason = tokio::select! {
        biased;
        cancelled = wait_cancel.as_mut() => { cancelled?; "cancelled" }
        () = sleep(CHUNK_PAUSE) => {
            write_chunk(&mut writer, prompt).await?;
            tokio::select! {
                biased;
                cancelled = wait_cancel.as_mut() => { cancelled?; "cancelled" }
                () = sleep(CHUNK_PAUSE) => "end_turn",
            }
        }
    };
    write_update(
        &mut writer,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": stop_reason}),
    )
    .await
}

async fn expect_request<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    peer: &mut AcpTransport<R, W>,
    expected: &str,
) -> Result<(RequestId, Value), TransportError> {
    match peer.read_frame().await? {
        Some(Frame::Request {
            id,
            method,
            params: Some(params),
        }) if method == expected => Ok((id, params)),
        _ => Err(TransportError::UnexpectedPromptFrame),
    }
}

async fn expect_cancel<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    peer: &mut AcpTransport<R, W>,
) -> Result<(), TransportError> {
    match peer.read_frame().await? {
        Some(Frame::Notification {
            method,
            params: Some(params),
        }) if method == "session/cancel" && params["sessionId"] == SESSION => Ok(()),
        _ => Err(TransportError::UnexpectedPromptFrame),
    }
}

async fn write_update<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    peer: &mut AcpTransport<R, W>,
    update: Value,
) -> Result<(), TransportError> {
    peer.write_frame(&Frame::Notification {
        method: "session/update".into(),
        params: Some(json!({"sessionId": SESSION, "update": update})),
    })
    .await
}

async fn write_chunk<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    peer: &mut AcpTransport<R, W>,
    text: &str,
) -> Result<(), TransportError> {
    write_update(
        peer,
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": MESSAGE,
            "content": {"type": "text", "text": text}
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::future::pending;

    use super::*;

    #[tokio::test]
    async fn streams_two_literal_chunks_and_completes() {
        let mut chunks = Vec::new();
        let text = "नमस्ते\n{not a tool request} ✓";
        let stop = run_fixture_turn(text, pending(), |chunk| chunks.push(chunk.to_owned()))
            .await
            .unwrap();
        assert_eq!(chunks, ["ACP fixture: ", text]);
        assert_eq!(stop, PromptStopReason::EndTurn);
    }

    #[tokio::test]
    async fn cancellation_after_first_chunk_receives_terminal_confirmation() {
        let (send, canceled) = tokio::sync::oneshot::channel();
        let mut send = Some(send);
        let mut chunks = Vec::new();
        let stop = run_fixture_turn(
            "must not be emitted",
            async { canceled.await.unwrap() },
            |chunk| {
                chunks.push(chunk.to_owned());
                if let Some(send) = send.take() {
                    send.send(()).unwrap();
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(chunks, ["ACP fixture: "]);
        assert_eq!(stop, PromptStopReason::Cancelled);
    }

    #[tokio::test]
    async fn empty_input_cannot_start_fixture_turn() {
        let result = run_fixture_turn("", pending(), |_| panic!("unexpected text")).await;
        assert_eq!(result, Err(TransportError::InvalidPromptRequest));
    }
}
