use super::*;
use crate::acp_transport::{Frame, decode_frame, encode_frame};
use serde_json::{Value, json};
use std::{future::pending, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex, split},
    sync::oneshot,
    time::timeout,
};

const TIME: Duration = Duration::from_secs(2);
const SESSION: &str = "generated-sequential-session";

fn client() -> ClientInfo {
    ClientInfo {
        name: "text-session-test".into(),
        version: "1".into(),
        title: None,
    }
}

fn cwd() -> &'static str {
    if cfg!(windows) {
        r"C:\generated-acp-session"
    } else {
        "/generated-acp-session"
    }
}

async fn receive(reader: &mut (impl AsyncBufRead + Unpin)) -> Frame {
    let mut bytes = Vec::new();
    assert!(reader.read_until(b'\n', &mut bytes).await.unwrap() > 0);
    decode_frame(bytes.strip_suffix(b"\n").unwrap()).unwrap()
}

async fn send(writer: &mut (impl AsyncWrite + Unpin), frame: Frame) {
    writer
        .write_all(&encode_frame(&frame).unwrap())
        .await
        .unwrap();
}

async fn request(reader: &mut (impl AsyncBufRead + Unpin), method: &str, offset: u64) -> Value {
    let Frame::Request {
        id,
        method: received,
        params,
    } = receive(reader).await
    else {
        panic!("expected request");
    };
    assert_eq!(id, request_id(offset));
    assert_eq!(received, method);
    params.unwrap()
}

async fn setup_peer(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    generation: ProtocolGeneration,
) {
    setup_peer_with_metadata(reader, writer, generation, json!({"sessionId":SESSION})).await;
}

async fn setup_peer_with_metadata(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    generation: ProtocolGeneration,
    setup: Value,
) {
    let init = request(reader, "initialize", 0).await;
    assert_eq!(init["clientCapabilities"], json!({}));
    assert_eq!(init["capabilities"], json!({}));
    let result = match generation {
        ProtocolGeneration::V1 => json!({"protocolVersion":1}),
        ProtocolGeneration::V2 => json!({
            "protocolVersion":2, "info":{"name":"generated-peer","version":"1"}
        }),
    };
    send(
        writer,
        Frame::Success {
            id: request_id(0),
            result,
        },
    )
    .await;
    assert_eq!(
        request(reader, "session/new", 1).await,
        json!({"cwd":cwd(),"mcpServers":[]})
    );
    send(
        writer,
        Frame::Success {
            id: request_id(1),
            result: setup,
        },
    )
    .await;
}

async fn begin_prompt(reader: &mut (impl AsyncBufRead + Unpin), offset: u64, text: &str) {
    assert_eq!(
        request(reader, "session/prompt", offset).await,
        json!({
            "sessionId":SESSION,"prompt":[{"type":"text","text":text}]
        })
    );
}

async fn update(writer: &mut (impl AsyncWrite + Unpin), session: &str, update: Value) {
    send(
        writer,
        Frame::Notification {
            method: "session/update".into(),
            params: Some(json!({"sessionId":session,"update":update})),
        },
    )
    .await;
}

async fn chunk(
    writer: &mut (impl AsyncWrite + Unpin),
    generation: ProtocolGeneration,
    session: &str,
    id: &str,
    text: &str,
) {
    let mut message = json!({
        "sessionUpdate":"agent_message_chunk", "content":{"type":"text","text":text},
    });
    if generation == ProtocolGeneration::V2 {
        message["messageId"] = json!(id);
    }
    update(writer, session, message).await;
}

async fn terminal(
    writer: &mut (impl AsyncWrite + Unpin),
    generation: ProtocolGeneration,
    offset: u64,
    reason: &str,
) {
    if generation == ProtocolGeneration::V2 {
        // A legal v2 idle preceding the prompt ACK is still terminal only
        // when the later addressed ACK also arrives.
        update(
            writer,
            SESSION,
            json!({
                "sessionUpdate":"state_update","state":"idle","stopReason":reason,
            }),
        )
        .await;
        send(
            writer,
            Frame::Success {
                id: request_id(offset),
                result: json!({}),
            },
        )
        .await;
    } else {
        send(
            writer,
            Frame::Success {
                id: request_id(offset),
                result: json!({"stopReason":reason}),
            },
        )
        .await;
    }
}

async fn open(
    stream: DuplexStream,
) -> AcpTextSession<BufReader<tokio::io::ReadHalf<DuplexStream>>, tokio::io::WriteHalf<DuplexStream>>
{
    let (read, write) = split(stream);
    AcpTextSession::open(BufReader::new(read), write, &client(), cwd(), pending())
        .await
        .unwrap()
}

#[tokio::test]
async fn one_fresh_session_handles_two_prompts_and_v1_or_v2_frames() {
    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        let (client_stream, peer) = duplex(4096);
        let startup = async move {
            let mut session = open(client_stream).await;
            assert_eq!(session.generation(), generation);
            assert_eq!(
                session
                    .run_text("skipped", async {}, |_, _| panic!("sent text"))
                    .await,
                Ok(TextTurnOutcome::NotStarted)
            );
            assert_eq!(
                session
                    .run_text("", pending(), |_, _| panic!("sent text"))
                    .await,
                Err(TextSessionError::InvalidText)
            );
            for (prompt, message, expected) in [("one", "m1", "first "), ("two", "m2", "second ")] {
                let mut seen = String::new();
                let result = session
                    .run_text(prompt, pending(), |text, id| {
                        assert_eq!(
                            id,
                            (generation == ProtocolGeneration::V2).then_some(message)
                        );
                        seen.push_str(text);
                    })
                    .await
                    .unwrap();
                assert_eq!(result, TextTurnOutcome::Finished(PromptStopReason::EndTurn));
                assert_eq!(seen, format!("{expected}reply"));
            }
        };
        let peer = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::with_capacity(7, read);
            setup_peer(&mut read, &mut write, generation).await;
            for (offset, prompt, message, prefix) in
                [(2, "one", "m1", "first "), (3, "two", "m2", "second ")]
            {
                begin_prompt(&mut read, offset, prompt).await;
                chunk(
                    &mut write,
                    generation,
                    "wrong-session",
                    message,
                    "must not be forwarded",
                )
                .await;
                chunk(&mut write, generation, SESSION, message, prefix).await;
                chunk(&mut write, generation, SESSION, message, "reply").await;
                terminal(&mut write, generation, offset, "end_turn").await;
            }
        };
        timeout(TIME, async { tokio::join!(startup, peer) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn distinguishes_stop_confirmation_and_crossing_non_cancelled_terminal() {
    for (generation, reason, outcome) in [
        (
            ProtocolGeneration::V1,
            "cancelled",
            TextTurnOutcome::StopConfirmed,
        ),
        (
            ProtocolGeneration::V2,
            "cancelled",
            TextTurnOutcome::StopConfirmed,
        ),
        (
            ProtocolGeneration::V2,
            "end_turn",
            TextTurnOutcome::TerminalAfterStopRequested(PromptStopReason::EndTurn),
        ),
    ] {
        let (client_stream, peer) = duplex(4096);
        let (stop, signal) = oneshot::channel();
        let client = async move {
            let mut session = open(client_stream).await;
            let result = session
                .run_text(
                    "cancel this",
                    async {
                        signal.await.unwrap();
                    },
                    |_, _| {},
                )
                .await;
            assert_eq!(result, Ok(outcome));
        };
        let peer = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::new(read);
            setup_peer(&mut read, &mut write, generation).await;
            begin_prompt(&mut read, 2, "cancel this").await;
            stop.send(()).unwrap();
            assert!(matches!(
                receive(&mut read).await, Frame::Notification {method, params}
                if method == "session/cancel" && params == Some(json!({"sessionId":SESSION}))
            ));
            terminal(&mut write, generation, 2, reason).await;
        };
        timeout(TIME, async { tokio::join!(client, peer) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn correlated_v2_prompt_ack_is_observed_before_an_incomplete_exchange_ends() {
    let (client_stream, peer) = duplex(4096);
    let (acknowledge, acknowledged) = oneshot::channel();
    let client = async move {
        let mut session = open(client_stream).await;
        let mut acknowledge = Some(acknowledge);
        let outcome = session
            .run_text_with_observations(
                "accept but never finish",
                pending(),
                |_| panic!("no text or invalidation was sent"),
                || {
                    acknowledge
                        .take()
                        .expect("one acknowledgement")
                        .send(())
                        .unwrap()
                },
            )
            .await;
        assert!(matches!(outcome, Err(TextSessionError::Transport(_))));
    };
    let peer = async move {
        let (read, mut write) = split(peer);
        let mut read = BufReader::new(read);
        setup_peer(&mut read, &mut write, ProtocolGeneration::V2).await;
        begin_prompt(&mut read, 2, "accept but never finish").await;
        send(
            &mut write,
            Frame::Success {
                id: request_id(2),
                result: json!({}),
            },
        )
        .await;
        acknowledged.await.unwrap();
        // No idle update: dropping the peer must fail the exchange even
        // though the correlated acknowledgement was observed.
    };
    timeout(TIME, async { tokio::join!(client, peer) })
        .await
        .unwrap();
}

#[tokio::test]
async fn rejects_callbacks_and_poisons_after_unsupported_requests_or_stale_ids() {
    for stale in [false, true] {
        let generation = ProtocolGeneration::V2;
        let (client_stream, peer) = duplex(4096);
        let client = async move {
            let mut session = open(client_stream).await;
            assert_eq!(
                session.run_text("first", pending(), |_, _| {}).await,
                Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))
            );
            let mut invalidations = 0;
            let result = session
                .run_text_with_observations(
                    "second",
                    pending(),
                    |observation| match observation {
                        TextObservation::Invalidated => invalidations += 1,
                        TextObservation::Chunk(..) => panic!("unexpected text was forwarded"),
                    },
                    || {},
                )
                .await;
            assert_eq!(invalidations, usize::from(stale));
            assert_eq!(
                result,
                Err(if stale {
                    TextSessionError::AssistantMessageCorrelation
                } else {
                    TextSessionError::Transport(TransportError::UnexpectedPromptFrame)
                })
            );
            assert_eq!(
                session.run_text("third", pending(), |_, _| {}).await,
                Err(TextSessionError::Closed)
            );
        };
        let peer = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::new(read);
            setup_peer(&mut read, &mut write, generation).await;
            begin_prompt(&mut read, 2, "first").await;
            chunk(&mut write, generation, SESSION, "previous-message", "ok").await;
            terminal(&mut write, generation, 2, "end_turn").await;
            begin_prompt(&mut read, 3, "second").await;
            if stale {
                chunk(&mut write, generation, SESSION, "previous-message", "late").await;
                chunk(
                    &mut write,
                    generation,
                    SESSION,
                    "previous-message",
                    "still late",
                )
                .await;
                chunk(
                    &mut write,
                    generation,
                    SESSION,
                    "fresh-message",
                    "not forwarded",
                )
                .await;
                terminal(&mut write, generation, 3, "end_turn").await;
            } else {
                send(
                    &mut write,
                    Frame::Request {
                        id: RequestId::String("callback".into()),
                        method: "session/request_permission".into(),
                        params: Some(json!({"sessionId":SESSION})),
                    },
                )
                .await;
            }
            // The unusable stream was dropped without a response/permission.
            let mut eof = Vec::new();
            assert_eq!(read.read_until(b'\n', &mut eof).await.unwrap(), 0);
        };
        timeout(TIME, async { tokio::join!(client, peer) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn cancellation_of_open_sends_nothing_and_abandoned_run_closes_stream() {
    let (client_stream, mut peer) = duplex(4096);
    let (read, write) = split(client_stream);
    assert!(matches!(
        AcpTextSession::open(BufReader::new(read), write, &client(), cwd(), async {}).await,
        Err(TextSessionError::StartupCancelled)
    ));
    let mut buffer = Vec::new();
    let mut peer_read = BufReader::new(&mut peer);
    assert_eq!(peer_read.read_until(b'\n', &mut buffer).await.unwrap(), 0);

    let (client_stream, peer) = duplex(4096);
    let (started, ready) = oneshot::channel();
    let client = async move {
        let mut session = open(client_stream).await;
        tokio::select! {
            outcome = session.run_text("abandon", pending(), |_, _| {}) => panic!("unexpected {outcome:?}"),
            result = ready => result.unwrap(),
        }
        assert_eq!(
            session.run_text("never sent", pending(), |_, _| {}).await,
            Err(TextSessionError::Closed)
        );
    };
    let peer = async move {
        let (read, mut write) = split(peer);
        let mut read = BufReader::new(read);
        setup_peer(&mut read, &mut write, ProtocolGeneration::V2).await;
        begin_prompt(&mut read, 2, "abandon").await;
        started.send(()).unwrap();
        let mut eof = Vec::new();
        assert_eq!(read.read_until(b'\n', &mut eof).await.unwrap(), 0);
    };
    timeout(TIME, async { tokio::join!(client, peer) })
        .await
        .unwrap();
}

#[tokio::test]
async fn adoption_requires_the_negotiated_session_and_fresh_counter() {
    let generation = ProtocolGeneration::V2;
    for (declared, id, offset) in [
        (ProtocolGeneration::V1, SESSION, 2),
        (generation, "wrong-session", 2),
        (generation, SESSION, 1),
        (generation, SESSION, u64::MAX),
    ] {
        let (client_stream, peer) = duplex(4096);
        let client = async move {
            let (read, write) = split(client_stream);
            let mut transport = AcpTransport::new(BufReader::new(read), write);
            transport
                .initialize(request_id(0), &client())
                .await
                .unwrap();
            transport.new_session(request_id(1), cwd()).await.unwrap();
            assert!(matches!(
                AcpTextSession::adopt_initialized(transport, declared, id.to_owned(), offset),
                Err(TextSessionError::Transport(
                    TransportError::InvalidSessionRequest
                ))
            ));
        };
        let peer = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::new(read);
            setup_peer(&mut read, &mut write, generation).await;
            let mut eof = Vec::new();
            assert_eq!(read.read_until(b'\n', &mut eof).await.unwrap(), 0);
        };
        timeout(TIME, async { tokio::join!(client, peer) })
            .await
            .unwrap();
    }
}

fn restore_request(
    generation: ProtocolGeneration,
    mode: RestoreMode,
) -> TextRestoreRequest<'static> {
    TextRestoreRequest {
        cwd: cwd(),
        session_id: SESSION,
        mode,
        expected_generation: generation,
    }
}

fn restore_initialize_response(generation: ProtocolGeneration) -> Frame {
    let result = match generation {
        ProtocolGeneration::V1 => json!({
            "protocolVersion":1,
            "agentCapabilities": {"loadSession":true,"sessionCapabilities":{"resume":{}}},
        }),
        ProtocolGeneration::V2 => json!({
            "protocolVersion":2,
            "info":{"name":"generated-peer","version":"1"},
            "capabilities":{"session":{}},
        }),
    };
    Frame::Success {
        id: request_id(0),
        result,
    }
}

async fn begin_restore(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    generation: ProtocolGeneration,
    mode: RestoreMode,
) {
    request(reader, "initialize", 0).await;
    send(writer, restore_initialize_response(generation)).await;
    let mut expected = json!({"sessionId":SESSION,"cwd":cwd(),"mcpServers":[]});
    let method = match (generation, mode) {
        (ProtocolGeneration::V1, RestoreMode::Load) => "session/load",
        (ProtocolGeneration::V2, RestoreMode::Load) => {
            expected["replayFrom"] = json!({"type":"start"});
            "session/resume"
        }
        (_, RestoreMode::Resume) => "session/resume",
    };
    assert_eq!(request(reader, method, 1).await, expected);
}

async fn complete_restore(writer: &mut (impl AsyncWrite + Unpin)) {
    send(
        writer,
        Frame::Success {
            id: request_id(1),
            result: json!({}),
        },
    )
    .await;
}

#[tokio::test]
async fn typed_restore_keeps_generated_replay_outside_future_prompts() {
    for (generation, mode) in [
        (ProtocolGeneration::V1, RestoreMode::Load),
        (ProtocolGeneration::V2, RestoreMode::Load),
        (ProtocolGeneration::V2, RestoreMode::Resume),
    ] {
        let (client_stream, peer) = duplex(4096);
        let local = async move {
            let (reader, writer) = split(client_stream);
            let (mut session, replay) = AcpTextSession::restore(
                BufReader::new(reader),
                writer,
                &client(),
                restore_request(generation, mode),
                pending(),
            )
            .await
            .unwrap();
            assert_eq!(session.generation(), generation);
            assert_eq!(replay.setup.session_id, SESSION);
            if mode == RestoreMode::Load {
                assert_eq!(replay.text_chunks.len(), 2);
                assert_eq!(replay.text_chunks[0].author, ReplayAuthor::Assistant);
                assert_eq!(replay.text_chunks[0].text, "seeded one");
                assert_eq!(replay.text_chunks[1].text, "seeded two");
                assert_eq!(
                    replay.text_chunks[0].message_id.as_deref(),
                    (generation == ProtocolGeneration::V2).then_some("seed-id")
                );
            } else {
                assert!(replay.text_chunks.is_empty());
            }
            let mut forwarded = Vec::new();
            assert_eq!(
                session
                    .run_text("fresh prompt", pending(), |text, id| {
                        forwarded.push((text.to_owned(), id.map(str::to_owned)));
                    })
                    .await,
                Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))
            );
            assert_eq!(
                forwarded,
                vec![(
                    "fresh output".into(),
                    (generation == ProtocolGeneration::V2).then_some("fresh-id".into())
                )]
            );
        };
        let peer = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::new(read);
            begin_restore(&mut read, &mut write, generation, mode).await;
            chunk(&mut write, generation, SESSION, "seed-id", "seeded one").await;
            chunk(&mut write, generation, SESSION, "seed-id", "seeded two").await;
            complete_restore(&mut write).await;
            begin_prompt(&mut read, 2, "fresh prompt").await;
            chunk(&mut write, generation, SESSION, "fresh-id", "fresh output").await;
            terminal(&mut write, generation, 2, "end_turn").await;
        };
        timeout(TIME, async { tokio::join!(local, peer) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn typed_restore_rejects_restored_ids_in_the_live_stream() {
    let generation = ProtocolGeneration::V2;
    let mode = RestoreMode::Load;
    let (client_stream, peer) = duplex(4096);
    let local = async move {
        let (reader, writer) = split(client_stream);
        let (mut session, replay) = AcpTextSession::restore(
            BufReader::new(reader),
            writer,
            &client(),
            restore_request(generation, mode),
            pending(),
        )
        .await
        .unwrap();
        assert_eq!(replay.text_chunks[0].author, ReplayAuthor::User);
        assert_eq!(
            session
                .run_text("started", pending(), |_, _| panic!(
                    "stale output forwarded"
                ))
                .await,
            Err(TextSessionError::AssistantMessageCorrelation)
        );
        assert_eq!(
            session.run_text("never sent", pending(), |_, _| {}).await,
            Err(TextSessionError::Closed)
        );
    };
    let peer = async move {
        let (read, mut write) = split(peer);
        let mut read = BufReader::new(read);
        begin_restore(&mut read, &mut write, generation, mode).await;
        update(
            &mut write,
            SESSION,
            json!({
                "sessionUpdate":"user_message_chunk","messageId":"restored",
                "content":{"type":"text","text":"prior user text"},
            }),
        )
        .await;
        complete_restore(&mut write).await;
        begin_prompt(&mut read, 2, "started").await;
        chunk(&mut write, generation, SESSION, "restored", "late replay").await;
        terminal(&mut write, generation, 2, "end_turn").await;
        let mut eof = Vec::new();
        assert_eq!(read.read_until(b'\n', &mut eof).await.unwrap(), 0);
    };
    timeout(TIME, async { tokio::join!(local, peer) })
        .await
        .unwrap();
}

#[tokio::test]
async fn typed_restore_cancels_before_writing_and_refuses_generation_mismatch() {
    let v2 = ProtocolGeneration::V2;
    let v1 = ProtocolGeneration::V1;
    let mode = RestoreMode::Load;
    let frames = encode_frame(&restore_initialize_response(v2)).unwrap();
    let mut output = Vec::new();
    assert!(matches!(
        AcpTextSession::restore(
            BufReader::new(frames.as_slice()),
            &mut output,
            &client(),
            restore_request(v2, mode),
            async {},
        )
        .await,
        Err(TextSessionError::StartupCancelled)
    ));
    assert!(output.is_empty());

    let mut polls = 0;
    let cancel_after_initialize = poll_fn(|_| {
        polls += 1;
        if polls == 1 {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    });
    assert!(matches!(
        AcpTextSession::restore(
            BufReader::new(frames.as_slice()),
            &mut output,
            &client(),
            restore_request(v2, mode),
            cancel_after_initialize,
        )
        .await,
        Err(TextSessionError::StartupCancelled)
    ));
    assert!(matches!(
        decode_frame(output.strip_suffix(b"\n").unwrap()).unwrap(),
        Frame::Request { method, .. } if method == "initialize"
    ));

    let (client_stream, peer) = duplex(4096);
    let local = async move {
        let (reader, writer) = split(client_stream);
        assert!(matches!(
            AcpTextSession::restore(
                BufReader::new(reader),
                writer,
                &client(),
                restore_request(v2, mode),
                pending(),
            )
            .await,
            Err(TextSessionError::Transport(
                TransportError::UnsupportedProtocol
            ))
        ));
    };
    let peer = async move {
        let (read, mut write) = split(peer);
        let mut read = BufReader::new(read);
        request(&mut read, "initialize", 0).await;
        send(&mut write, restore_initialize_response(v1)).await;
        let mut eof = Vec::new();
        assert_eq!(read.read_until(b'\n', &mut eof).await.unwrap(), 0);
    };
    timeout(TIME, async { tokio::join!(local, peer) })
        .await
        .unwrap();
}

fn model_options(generation: ProtocolGeneration, current: &str) -> Value {
    let id = if generation == ProtocolGeneration::V1 {
        "id"
    } else {
        "configId"
    };
    json!([{
        (id):"model","name":"Generated model","type":"select","currentValue":current,
        "options":[
            {"value":"standard","name":"Standard"},
            {"value":"alternate","name":"Alternate"},
            {"value":"","name":"Default"}
        ]
    }])
}

async fn setup_model_peer(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    generation: ProtocolGeneration,
) {
    let options = model_options(generation, "standard");
    setup_peer_with_metadata(
        reader,
        writer,
        generation,
        json!({"sessionId":SESSION,"configOptions":options}),
    )
    .await;
}

#[tokio::test]
async fn option_exchange_keeps_latest_pushed_configuration_and_sequential_prompt_ids() {
    use crate::acp_option_update::{OptionUpdateError, OptionValue};
    use crate::acp_transport::SessionConfigValue;

    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        let (client_stream, peer) = duplex(4096);
        let client_turn = async move {
            let mut session = open(client_stream).await;
            let current = |session: &AcpTextSession<_, _>| -> String {
                let SessionConfigValue::Select { current, .. } =
                    &session.option_snapshot().unwrap().config_options[0].value
                else {
                    panic!("not a select");
                };
                current.clone()
            };
            assert_eq!(current(&session), "standard");
            assert_eq!(
                session
                    .set_advertised_option("model", OptionValue::Select("standard"), pending())
                    .await,
                Ok(TextOptionOutcome::Unchanged)
            );
            assert_eq!(
                session
                    .set_advertised_option("model", OptionValue::Select("not-listed"), pending())
                    .await,
                Err(TextSessionError::InvalidOption(
                    OptionUpdateError::UnlistedValue
                ))
            );
            assert_eq!(
                session
                    .set_advertised_option("model", OptionValue::Select("alternate"), async {})
                    .await,
                Ok(TextOptionOutcome::NotStarted)
            );
            assert_eq!(
                session
                    .set_advertised_option(
                        "model",
                        OptionValue::DisplaySelect("_t3/empty"),
                        pending()
                    )
                    .await,
                Ok(TextOptionOutcome::Revised)
            );
            assert_eq!(current(&session), "");
            assert_eq!(
                session
                    .set_advertised_option("model", OptionValue::Select(""), pending())
                    .await,
                Ok(TextOptionOutcome::Unchanged)
            );
            assert_eq!(
                session.run_text("reply", pending(), |_, _| {}).await,
                Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))
            );
        };
        let peer_turn = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::new(read);
            setup_model_peer(&mut read, &mut write, generation).await;
            let params = request(&mut read, "session/set_config_option", 2).await;
            let mut expected = json!({"sessionId":SESSION,"configId":"model","value":""});
            if generation == ProtocolGeneration::V2 {
                expected["type"] = json!("id");
            }
            assert_eq!(params, expected);
            for value in ["alternate", ""] {
                update(
                    &mut write,
                    SESSION,
                    json!({"sessionUpdate":"config_option_update","configOptions":model_options(generation, value)}),
                )
                .await;
            }
            send(
                &mut write,
                Frame::Success {
                    id: request_id(2),
                    result: json!({"configOptions":model_options(generation, "standard")}),
                },
            )
            .await;
            begin_prompt(&mut read, 3, "reply").await;
            terminal(&mut write, generation, 3, "end_turn").await;
        };
        timeout(TIME, async { tokio::join!(client_turn, peer_turn) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn option_exchange_closes_on_callback_wrong_id_and_oversize_without_replies() {
    use super::TextSessionError::*;
    use crate::acp_option_update::OptionValue;

    for (reply, expected) in [
        (
            Frame::Request {
                id: RequestId::Number(788.into()),
                method: "session/request_permission".into(),
                params: Some(json!({"sessionId":SESSION})),
            },
            UnexpectedOptionFrame,
        ),
        (
            Frame::Success {
                id: request_id(77),
                result: json!({"configOptions":[]}),
            },
            UnexpectedOptionFrame,
        ),
        (
            Frame::Success {
                id: request_id(2),
                result: json!({"configOptions":vec![json!({}); 129]}),
            },
            InvalidOptionSnapshot,
        ),
        (
            Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({
                    "sessionId":"unrelated-session",
                    "update":{"sessionUpdate":"config_option_update","configOptions":[]}
                })),
            },
            UnexpectedOptionFrame,
        ),
    ] {
        let generation = ProtocolGeneration::V1;
        let (stream, peer) = duplex(4096);
        let client_turn = async move {
            let mut session = open(stream).await;
            assert_eq!(
                session
                    .set_advertised_option("model", OptionValue::Select("alternate"), pending())
                    .await,
                Err(expected)
            );
            assert!(session.option_snapshot().is_none());
            assert_eq!(
                session.run_text("never sent", pending(), |_, _| {}).await,
                Err(Closed)
            );
        };
        let peer_turn = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::new(read);
            setup_model_peer(&mut read, &mut write, generation).await;
            request(&mut read, "session/set_config_option", 2).await;
            send(&mut write, reply).await;
            assert_eq!(read.read(&mut [0]).await.unwrap(), 0);
        };
        timeout(TIME, async { tokio::join!(client_turn, peer_turn) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn option_exchange_closes_if_cancellation_crosses_a_sent_request() {
    use crate::acp_option_update::OptionValue;

    let (stream, peer) = duplex(4096);
    let (cancel, seen) = oneshot::channel();
    let client_turn = async move {
        let mut session = open(stream).await;
        let result = session
            .set_advertised_option("model", OptionValue::Select("alternate"), async {
                seen.await.unwrap();
            })
            .await;
        assert_eq!(result, Err(TextSessionError::OptionWriteInterrupted));
        assert!(session.option_snapshot().is_none());
        assert_eq!(
            session.run_text("never sent", pending(), |_, _| {}).await,
            Err(TextSessionError::Closed)
        );
    };
    let peer_turn = async move {
        let (read, mut write) = split(peer);
        let mut read = BufReader::new(read);
        setup_model_peer(&mut read, &mut write, ProtocolGeneration::V1).await;
        request(&mut read, "session/set_config_option", 2).await;
        cancel.send(()).unwrap();
        assert_eq!(read.read(&mut [0]).await.unwrap(), 0);
    };
    timeout(TIME, async { tokio::join!(client_turn, peer_turn) })
        .await
        .unwrap();
}

fn legacy_modes() -> Value {
    json!({
        "currentModeId":"read",
        "availableModes":[
            {"id":"read","name":"Read"},
            {"id":"edit","name":"Edit"},
            {"id":"review","name":"Review"}
        ]
    })
}

#[tokio::test]
async fn legacy_modes_only_uses_set_mode_and_next_prompt_keeps_order() {
    for pushed in [None, Some("review")] {
        let (stream, peer) = duplex(4096);
        let client = async move {
            let mut session = open(stream).await;
            assert_eq!(
                session.set_advertised_mode("unknown", pending()).await,
                Err(TextSessionError::InvalidMode)
            );
            assert_eq!(
                session.set_advertised_mode("read", pending()).await,
                Ok(TextOptionOutcome::Unchanged)
            );
            assert_eq!(
                session.set_advertised_mode("edit", async {}).await,
                Ok(TextOptionOutcome::NotStarted)
            );
            assert_eq!(
                session.set_advertised_mode("edit", pending()).await,
                Ok(TextOptionOutcome::Revised)
            );
            let setup = session.option_snapshot().unwrap();
            assert_eq!(
                setup.legacy_modes.as_ref().unwrap().current_mode_id,
                pushed.unwrap_or("edit")
            );
            assert_eq!(setup.config_options.len(), usize::from(pushed.is_some()));
            assert_eq!(
                session.run_text("reply", pending(), |_, _| {}).await,
                Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))
            );
        };
        let provider = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::new(read);
            setup_peer_with_metadata(
                &mut read,
                &mut write,
                ProtocolGeneration::V1,
                json!({"sessionId":SESSION,"modes":legacy_modes()}),
            )
            .await;
            assert_eq!(
                request(&mut read, "session/set_mode", 2).await,
                json!({"sessionId":SESSION,"modeId":"edit"})
            );
            if let Some(reported) = pushed {
                update(
                    &mut write,
                    SESSION,
                    json!({"sessionUpdate":"config_option_update",
                    "configOptions":model_options(ProtocolGeneration::V1,"standard")}),
                )
                .await;
                update(
                    &mut write,
                    SESSION,
                    json!({"sessionUpdate":"current_mode_update",
                    "currentModeId":reported}),
                )
                .await;
            }
            send(
                &mut write,
                Frame::Success {
                    id: request_id(2),
                    result: json!({}),
                },
            )
            .await;
            begin_prompt(&mut read, 3, "reply").await;
            terminal(&mut write, ProtocolGeneration::V1, 3, "end_turn").await;
        };
        timeout(TIME, async { tokio::join!(client, provider) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn advertised_modern_mode_wins_over_v1_legacy_mode_list() {
    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        let (stream, peer) = duplex(4096);
        let options = |current| {
            let key = if generation == ProtocolGeneration::V1 {
                "id"
            } else {
                "configId"
            };
            json!([{(key):"operation", "name":"Mode", "category":"mode","type":"select",
                "currentValue":current,"options":[{"value":"plan","name":"Plan"},{"value":"ask","name":"Ask"}]}])
        };
        let client = async move {
            let mut session = open(stream).await;
            assert_eq!(
                session.set_advertised_mode("ask", pending()).await,
                Ok(TextOptionOutcome::Revised)
            );
            assert_eq!(
                session.set_advertised_mode("ask", pending()).await,
                Ok(TextOptionOutcome::Unchanged)
            );
        };
        let provider = async move {
            let (read, mut write) = split(peer);
            let mut read = BufReader::new(read);
            setup_peer_with_metadata(
                &mut read,
                &mut write,
                generation,
                json!({"sessionId":SESSION,"modes":legacy_modes(),"configOptions":options("plan")}),
            )
            .await;
            let mut expected = json!({"sessionId":SESSION,"configId":"operation","value":"ask"});
            if generation == ProtocolGeneration::V2 {
                expected["type"] = json!("id");
            }
            assert_eq!(
                request(&mut read, "session/set_config_option", 2).await,
                expected
            );
            send(
                &mut write,
                Frame::Success {
                    id: request_id(2),
                    result: json!({"configOptions":options("ask")}),
                },
            )
            .await;
        };
        timeout(TIME, async { tokio::join!(client, provider) })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn malformed_legacy_mode_update_closes_uncertain_session() {
    let (stream, peer) = duplex(4096);
    let client = async move {
        let mut session = open(stream).await;
        assert_eq!(
            session.set_advertised_mode("edit", pending()).await,
            Err(TextSessionError::InvalidOptionSnapshot)
        );
        assert!(session.option_snapshot().is_none());
        assert_eq!(
            session.run_text("reply", pending(), |_, _| {}).await,
            Err(TextSessionError::Closed)
        );
    };
    let provider = async move {
        let (read, mut write) = split(peer);
        let mut read = BufReader::new(read);
        setup_peer_with_metadata(
            &mut read,
            &mut write,
            ProtocolGeneration::V1,
            json!({"sessionId":SESSION,"modes":legacy_modes()}),
        )
        .await;
        request(&mut read, "session/set_mode", 2).await;
        update(
            &mut write,
            SESSION,
            json!({"sessionUpdate":"current_mode_update","currentModeId":"unlisted"}),
        )
        .await;
    };
    timeout(TIME, async { tokio::join!(client, provider) })
        .await
        .unwrap();
}

#[tokio::test]
async fn plan_observer_delivers_only_active_typed_plans_without_changing_reply() {
    use crate::acp_transport::{PlanContent, PlanEntry, PlanIdentity, PlanStepStatus};

    for generation in [ProtocolGeneration::V1, ProtocolGeneration::V2] {
        let (client, peer) = duplex(4096);
        let plan = |step: &str| {
            let entries = json!([
                {"content": step, "status":"in_progress", "priority":"high"},
                {"content":"  ", "status":"completed", "priority":"low"}
            ]);
            match generation {
                ProtocolGeneration::V1 => json!({"sessionUpdate":"plan","entries":entries}),
                ProtocolGeneration::V2 => json!({
                    "sessionUpdate":"plan_update",
                    "plan":{"planId":" legacy ","type":"items","entries":entries}
                }),
            }
        };
        let session_side = async move {
            let mut session = open(client).await;
            let mut reply = String::new();
            let mut plans = Vec::new();
            assert_eq!(
                session
                    .run_text_with_plan_updates(
                        "start",
                        pending(),
                        |text, _| reply.push_str(text),
                        |plan| plans.push(plan),
                    )
                    .await,
                Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))
            );
            assert_eq!(reply, "first second");
            assert_eq!(
                plans,
                [PlanUpdate {
                    identity: match generation {
                        ProtocolGeneration::V1 => PlanIdentity::Legacy,
                        ProtocolGeneration::V2 => PlanIdentity::Native("legacy".into()),
                    },
                    content: PlanContent::Items(vec![
                        PlanEntry {
                            step: "prepare".into(),
                            status: PlanStepStatus::InProgress,
                        },
                        PlanEntry {
                            step: "Step 2".into(),
                            status: PlanStepStatus::Completed,
                        },
                    ]),
                }]
            );
            assert_eq!(
                session.run_text("no observer", pending(), |_, _| {}).await,
                Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))
            );
        };
        let peer_side = async move {
            let (read, mut writer) = split(peer);
            let mut read = BufReader::new(read);
            setup_peer(&mut read, &mut writer, generation).await;
            begin_prompt(&mut read, 2, "start").await;
            update(&mut writer, "foreign", plan("foreign")).await;
            chunk(&mut writer, generation, SESSION, "turn-1", "first ").await;
            update(&mut writer, SESSION, plan("  prepare ")).await;
            chunk(&mut writer, generation, SESSION, "turn-1", "second").await;
            if generation == ProtocolGeneration::V2 {
                update(
                    &mut writer,
                    SESSION,
                    json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
                )
                .await;
                update(&mut writer, SESSION, plan("after idle")).await;
                send(
                    &mut writer,
                    Frame::Success {
                        id: request_id(2),
                        result: json!({}),
                    },
                )
                .await;
            } else {
                terminal(&mut writer, generation, 2, "end_turn").await;
            }
            begin_prompt(&mut read, 3, "no observer").await;
            let mut invalid = plan("never rendered");
            match generation {
                ProtocolGeneration::V1 => invalid["entries"] = json!({"invalid":true}),
                ProtocolGeneration::V2 => invalid["plan"]["entries"] = json!({"invalid":true}),
            }
            update(&mut writer, SESSION, invalid).await;
            terminal(&mut writer, generation, 3, "end_turn").await;
        };
        timeout(TIME, async {
            tokio::join!(session_side, peer_side);
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn plan_budget_never_starves_reply_and_does_not_resume_after_overspend() {
    let (client, peer) = duplex(4096);
    let generation = ProtocolGeneration::V2;
    let session_side = async move {
        let mut session = open(client).await;
        let mut reply = String::new();
        let mut plan_count = 0;
        assert_eq!(
            session
                .run_text_with_plan_updates(
                    "start",
                    pending(),
                    |text, _| reply.push_str(text),
                    |_| plan_count += 1
                )
                .await,
            Ok(TextTurnOutcome::Finished(PromptStopReason::EndTurn))
        );
        assert_eq!(reply, "after plan flood");
        assert_eq!(plan_count, 4);
    };
    let peer_side = async move {
        let (read, mut writer) = split(peer);
        let mut read = BufReader::new(read);
        setup_peer(&mut read, &mut writer, generation).await;
        begin_prompt(&mut read, 2, "start").await;
        for _ in 0..5 {
            update(
                &mut writer,
                SESSION,
                json!({
                    "sessionUpdate":"plan_update",
                    "plan":{"planId":"p","type":"markdown","content":"a".repeat(31 * 1024)}
                }),
            )
            .await;
        }
        update(
            &mut writer,
            SESSION,
            json!({"sessionUpdate":"plan_removed","planId":"p"}),
        )
        .await;
        chunk(
            &mut writer,
            generation,
            SESSION,
            "reply",
            "after plan flood",
        )
        .await;
        terminal(&mut writer, generation, 2, "end_turn").await;
    };
    timeout(TIME, async {
        tokio::join!(session_side, peer_side);
    })
    .await
    .unwrap();
}
