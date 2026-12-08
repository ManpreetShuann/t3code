//! Consume the private first-launch grant to submit one persisted prompt to
//! its injected peer. Local ACP admission is not a durable delivery ACK.
#[path = "root_launch_wire_ack.rs"]
pub(in crate::services::orch_engine) mod wire_ack;

use super::*;
use crate::services::orch_engine::provider::{AdapterEvent, TurnInput};
use serde_json::Map;
use tokio::sync::broadcast;

pub(in crate::services::orch_engine) struct PendingPrivateRootLaunchPrompt {
    grant: ClaimedRootLaunchStart,
    peer: OpenedPrivateRootLaunchPeer,
    frames: broadcast::Receiver<AdapterEvent>,
}

impl ClaimedRootLaunchStart {
    pub(in crate::services::orch_engine) async fn send_private_root_fixture_prompt(
        self,
        peer: OpenedPrivateRootLaunchPeer,
    ) -> Stored<PendingPrivateRootLaunchPrompt> {
        let frames = peer.live.subscribe();
        let input = self.read_running_prompt(&peer)?;
        // No await between the final proof and invoking this one retained
        // peer. The consumed grant and peer drop on error or cancellation.
        tokio::time::timeout(Duration::from_secs(3), peer.live.start_turn(input))
            .await
            .map_err(|_| refused())?
            .map_err(|_| refused())?;
        Ok(PendingPrivateRootLaunchPrompt {
            grant: self,
            peer,
            frames,
        })
    }

    fn read_running_prompt(&self, peer: &OpenedPrivateRootLaunchPeer) -> Stored<TurnInput> {
        let tx = self
            .released
            .seed
            .0
            .store
            .connection()
            .unchecked_transaction()?;
        let input = self.read_running_prompt_in(&tx, peer)?;
        tx.commit()?;
        Ok(input)
    }

    fn read_running_prompt_in(
        &self,
        tx: &Transaction<'_>,
        peer: &OpenedPrivateRootLaunchPeer,
    ) -> Stored<TurnInput> {
        let sealed = &self.released;
        let seed = &sealed.seed.0;
        if !self.peer_open_attempted || peer.live.provider_session() != peer.binding.ready() {
            return Err(refused());
        }
        let receipts = ReceiptStore::on_connection(tx);
        let launch_at = seed.preparing["updatedAt"].as_str().ok_or_else(refused)?;
        for (cmd, kind, sequence, at) in [
            (&seed.command, "thread.create", seed.sequence, launch_at),
            (
                &sealed.command,
                "prepared-run.release",
                sealed.sequence,
                sealed.witness.occurred_at.as_str(),
            ),
        ] {
            let proof = receipts.get(cmd.as_str())?.ok_or_else(refused)?;
            if proof.status != "accepted"
                || proof.error.is_some()
                || proof.command_type != kind
                || proof.aggregate_kind != Aggregate::Thread
                || proof.aggregate_id != seed.thread.as_str()
                || proof.accepted_at != at
                || safe_sequence(proof.result_sequence)? != sequence
            {
                return Err(refused());
            }
        }
        let released_at = &sealed.witness.occurred_at;
        let snapshot = super::super::running_facts::exact_released_projection(sealed, released_at)?;
        let [attempt] = snapshot.attempts.as_slice() else {
            return Err(refused());
        };
        let [root] = snapshot.nodes.as_slice() else {
            return Err(refused());
        };
        let [message] = snapshot.messages.as_slice() else {
            return Err(refused());
        };
        let attempt = RunAttemptId::new(id(attempt)?);
        let root = NodeId::new(id(root)?);
        let thread = seed.thread.as_str();
        let session = seed.provider_session.as_str();
        let provider = seed.provider_thread.as_str();
        let model = peer.live.confirmed_startup_model().ok_or_else(refused)?;
        require_current_start_claim(
            tx,
            &StartDeliveryClaim {
                effect: &sealed.witness.effect,
                worker_id: self.lease.lease_owner.as_deref().ok_or_else(refused)?,
                claim_attempt_count: 1,
            },
            &RunStartTarget {
                thread: &seed.thread,
                run: &seed.run,
                attempt: &attempt,
                root_node: &root,
                provider_thread: &seed.provider_thread,
                provider_session: &seed.provider_session,
                instance: &seed.instance,
                driver: "acp",
            },
        )?;
        let healthy: bool = tx.query_row(
            "SELECT
              (SELECT count(*) FROM orchestration_events)=19
              AND (SELECT count(*) FROM orchestration_command_receipts)=3
              AND (SELECT count(*) FROM orchestration_v2_effect_outbox)=1
              AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3)
              AND EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
                WHERE provider_session_id=?4 AND thread_id=?3)
              AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_turns)",
            params![
                sealed.witness.effect.as_str(),
                sealed.command.as_str(),
                thread,
                session
            ],
            |r| r.get(0),
        )?;
        if !healthy {
            return Err(refused());
        }
        for (index, (kind, payload)) in [
            ("checkpoint-scope.created", &sealed.witness.payloads[0]),
            ("node.updated", &sealed.witness.payloads[1]),
            ("turn-item.updated", &sealed.witness.payloads[2]),
            ("run.updated", &sealed.witness.payloads[3]),
        ]
        .into_iter()
        .enumerate()
        {
            let (sequence, raw): (i64, String) = tx.query_row(
                "SELECT sequence,payload_json FROM orchestration_events WHERE stream_id=?1
                 AND stream_version=?2 AND command_id=?3 AND correlation_id=?3 AND event_type=?4
                 AND occurred_at=?5 AND aggregate_kind='thread' AND actor_kind='server'
                 AND causation_event_id IS NULL AND application_event_version=2
                 AND octet_length(payload_json)<=65536",
                params![
                    thread,
                    8 + index as i64,
                    sealed.command.as_str(),
                    kind,
                    released_at.as_str()
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let sequence = safe_sequence(sequence)?;
            if sequence <= seed.sequence
                || (index == 3 && sequence != sealed.sequence)
                || serde_json::from_str::<Value>(&raw).map_err(|_| refused())? != *payload
            {
                return Err(refused());
            }
        }
        let original_message: String = tx.query_row(
            "SELECT payload_json FROM orchestration_events WHERE stream_id=?1
             AND stream_version=5 AND command_id=?2 AND correlation_id=?2 AND event_type='message.updated'
             AND occurred_at=?3 AND aggregate_kind='thread' AND actor_kind='server'
             AND causation_event_id IS NULL AND application_event_version=2
             AND octet_length(payload_json)<=65536",
            params![thread, seed.command.as_str(), launch_at],
            |r| r.get(0),
        )?;
        if serde_json::from_str::<Value>(&original_message).map_err(|_| refused())? != *message {
            return Err(refused());
        }
        let at: String = tx.query_row(
            "SELECT occurred_at FROM orchestration_events WHERE stream_id=?1
              AND stream_version=17 AND event_type='provider-session.attached'
              AND command_id IS NULL AND sequence=(SELECT max(sequence) FROM orchestration_events)",
            [thread],
            |r| r.get(0),
        )?;
        let now = Timestamp::new(at);
        let facts = super::super::running_facts::plan_root_launch_running_facts(
            sealed,
            &snapshot,
            &peer.binding,
            model,
            released_at,
            &now,
            &mut IdAllocator::random(),
        )?;
        for (index, event) in facts.start.iter().chain([&facts.attachment]).enumerate() {
            let (sequence, raw): (i64, String) = tx.query_row(
                "SELECT sequence,payload_json FROM orchestration_events WHERE stream_id=?1
                  AND stream_version=?2 AND event_type=?3 AND occurred_at=?4
                  AND command_id IS NULL AND aggregate_kind='thread' AND actor_kind='server'
                  AND application_event_version=2 AND octet_length(payload_json)<=65536",
                params![thread, 12 + index as i64, event.kind.as_str(), now.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if safe_sequence(sequence)? <= sealed.sequence
                || serde_json::from_str::<Value>(&raw).map_err(|_| refused())? != event.payload
            {
                return Err(refused());
            }
        }
        let mut app = snapshot.thread.clone().ok_or_else(refused)?;
        app["activeProviderThreadId"] = json!(provider);
        app["updatedAt"] = json!(now);
        for (query, expected) in [
            (
                "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1 AND thread_id=?2 AND archived_at IS NULL AND deleted_at IS NULL AND active_provider_thread_id IS NOT NULL",
                &app,
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_provider_sessions WHERE provider_session_id=?1 AND thread_id=?2 AND status='ready' AND driver='acp'",
                &facts.start[0].payload,
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1 AND thread_id=?2 AND status='active' AND first_run_ordinal=1 AND last_run_ordinal=1",
                &facts.start[1].payload,
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_runs WHERE run_id=?1 AND thread_id=?2 AND status='running'",
                &facts.start[2].payload,
            ),
            (
                "SELECT a.payload_json FROM orchestration_v2_projection_run_attempts a JOIN orchestration_v2_projection_runs r USING(run_id) WHERE a.attempt_id=?1 AND r.thread_id=?2 AND a.status='running'",
                &facts.start[3].payload,
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_nodes WHERE node_id=?1 AND thread_id=?2 AND status='running'",
                &facts.start[4].payload,
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_messages WHERE message_id=?1 AND thread_id=?2 AND role='user' AND streaming=0",
                message,
            ),
            (
                "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes WHERE scope_id=?1 AND thread_id=?2 AND kind='root_run'",
                &sealed.witness.payloads[0],
            ),
            (
                "SELECT i.payload_json FROM orchestration_v2_projection_turn_items i JOIN orchestration_v2_turn_item_positions p USING(thread_id,turn_item_id,ordinal) WHERE i.turn_item_id=?1 AND i.thread_id=?2 AND i.ordinal=1000002 AND i.status='completed'",
                &sealed.witness.payloads[2],
            ),
        ] {
            assert_projection(tx, query, thread, expected)?;
        }
        Ok(TurnInput {
            thread_id: seed.thread.clone(),
            run_id: seed.run.clone(),
            run_ordinal: 1,
            provider_turn_ordinal: 1,
            attempt_id: attempt,
            root_node_id: root,
            app_thread: app,
            provider_thread: facts.start[1].payload.clone(),
            message: json!({
                "messageId": seed.message,
                "text": message["text"],
                "attachments": [],
                "createdBy": "user",
                "creationSource": message["creationSource"],
            }),
            model_selection: seed.preparing["thread"]["modelSelection"]
                .as_object()
                .ok_or_else(refused)?
                .clone(),
            runtime_policy: Map::from_iter([
                ("runtimeMode".into(), json!("approval-required")),
                ("interactionMode".into(), json!("default")),
                ("cwd".into(), Value::Null),
            ]),
            rest: Map::from_iter([("nativeThreadHasTurns".into(), Value::Bool(false))]),
        })
    }
}

#[cfg(all(unix, feature = "private-first-message-fixture"))]
mod developer_fixture {
    use super::*;
    use crate::{
        acp_transport::{AcpTransport, Frame},
        services::orch_engine::client_thread_create_intake::first_message_fixture_intake::FirstMessageFixtureHandoff,
    };
    use std::{io, time::Duration};
    use tokio::{
        io::{BufReader, DuplexStream, duplex, split},
        time::timeout,
    };

    const SESSION: &str = "fixture-launch-prompt";
    const REPLY: &str = "One actual fixture reply";

    impl FirstMessageFixtureHandoff {
        pub(crate) async fn complete_developer_launch(self) -> io::Result<Value> {
            let seed = self.into_seed();
            let parts = &seed.0;
            let thread = parts.thread.as_str().to_owned();
            let message = parts.message.as_str().to_owned();
            let sequence = parts.sequence;
            let [user] = parts.preparing["messages"]
                .as_array()
                .ok_or_else(failed)?
                .as_slice()
            else {
                return Err(failed());
            };
            if user["id"].as_str() != Some(message.as_str())
                || user["threadId"].as_str() != Some(thread.as_str())
            {
                return Err(failed());
            }
            let text = user["text"].as_str().ok_or_else(failed)?.to_owned();
            let model = parts.preparing["thread"]["modelSelection"]["model"]
                .as_str()
                .ok_or_else(failed)?
                .to_owned();
            let (events, effects): (u32, u32) = parts
                .store
                .connection()
                .query_row(
                    "SELECT (SELECT count(*) FROM orchestration_events),
                        (SELECT count(*) FROM orchestration_v2_effect_outbox)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|_| failed())?;
            if (events, effects) != (9, 0) {
                return Err(failed());
            }
            let (local, remote) = duplex(4096);
            let run = async {
                let mut claim = seed
                    .release_private_root()
                    .map_err(|_| failed())?
                    .claim_private_root_start()
                    .await
                    .map_err(|_| failed())?;
                let peer = claim
                    .open_private_root_fixture_peer(local)
                    .await
                    .map_err(|_| failed())?;
                claim
                    .persist_private_launch_running(peer.binding(), &model, &Timestamp::now())
                    .map_err(|_| failed())?;
                claim
                    .send_private_root_fixture_prompt(peer)
                    .await
                    .map_err(|_| failed())?
                    .observe_and_ack_private_root_fixture_start()
                    .await
                    .map_err(|_| failed())?
                    .settle_private_root_fixture_completion()
                    .map_err(|_| failed())?
                    .reopen_private_completed_root()
                    .map_err(|_| failed())
            };
            // Both futures are owned here so timeout or error drops both ends.
            let (transcript, ()) = timeout(Duration::from_secs(8), async {
                tokio::try_join!(run, fixture_peer(remote, &model, &text))
            })
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "private fixture completion expired",
                )
            })??;
            if transcript[0].as_array().map(Vec::len) != Some(2)
                || transcript[1].as_array().map(Vec::len) != Some(3)
                || transcript[0][0]["threadId"].as_str() != Some(thread.as_str())
                || transcript[0][0]["id"].as_str() != Some(message.as_str())
                || transcript[0][0]["text"].as_str() != Some(text.as_str())
                || transcript[0][1]["text"].as_str() != Some(REPLY)
                || transcript[2]["threadId"].as_str() != Some(thread.as_str())
                || transcript[2]["status"] != "completed"
            {
                return Err(failed());
            }
            Ok(serde_json::json!({
                "threadId": thread,
                "launchSequence": sequence,
                "promptCount": 1,
                "reopened": true
            }))
        }
    }

    async fn fixture_peer(stream: DuplexStream, model: &str, text: &str) -> io::Result<()> {
        let (reader, writer) = split(stream);
        let mut wire = AcpTransport::new(BufReader::new(reader), writer);
        for (expected, result) in [
            (
                "initialize",
                serde_json::json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}}),
            ),
            (
                "session/new",
                serde_json::json!({
                    "sessionId":SESSION,
                    "configOptions":[{"configId":"model","name":"Fixture","category":"model",
                        "type":"select","currentValue":model,
                        "options":[{"value":model,"name":"Fixture"}]}]
                }),
            ),
        ] {
            let Some(Frame::Request { id, method, .. }) =
                wire.read_frame().await.map_err(|_| failed())?
            else {
                return Err(failed());
            };
            if method != expected {
                return Err(failed());
            }
            wire.write_frame(&Frame::Success { id, result })
                .await
                .map_err(|_| failed())?;
        }
        let Some(Frame::Request {
            id,
            method,
            params: Some(params),
        }) = wire.read_frame().await.map_err(|_| failed())?
        else {
            return Err(failed());
        };
        if method != "session/prompt"
            || params
                != serde_json::json!({
                    "sessionId":SESSION,"prompt":[{"type":"text","text":text}]
                })
        {
            return Err(failed());
        }
        for update in [
            serde_json::json!({"sessionUpdate":"agent_message_chunk","messageId":"only-reply",
                "content":{"type":"text","text":REPLY}}),
            serde_json::json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
        ] {
            wire.write_frame(&Frame::Notification {
                method: "session/update".into(),
                params: Some(serde_json::json!({"sessionId":SESSION,"update":update})),
            })
            .await
            .map_err(|_| failed())?;
        }
        wire.write_frame(&Frame::Success {
            id,
            result: serde_json::json!({}),
        })
        .await
        .map_err(|_| failed())?;
        if wire.read_frame().await.map_err(|_| failed())?.is_some() {
            return Err(failed());
        }
        Ok(())
    }

    fn failed() -> io::Error {
        io::Error::other("private fixture completion failed")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        acp_transport::{AcpTransport, Frame},
        services::orch_engine::{
            client_thread_create_intake::{
                ClientThreadCreateScope,
                first_message_fixture_intake::{FirstMessageFixture, FirstMessageFixtureHandoff},
            },
            command::ServerCommand,
            dormant_shell_owner::root_launch_admission::root_launch_transfer::PreparingRootLaunchSeed,
            ids::MessageId,
        },
    };
    use tokio::{
        io::{BufReader, duplex, split},
        sync::oneshot,
        time::timeout,
    };

    #[tokio::test]
    async fn private_first_launch_writes_exactly_one_saved_prompt_to_the_peer() {
        exercise_first_launch(None, false).await;
    }

    #[tokio::test]
    async fn peer_observed_private_launch_persists_ordinal_one_and_acks_atomically() {
        exercise_first_launch(Some(false), false).await;
        exercise_first_launch(Some(true), false).await;
    }

    #[tokio::test]
    async fn private_terminal_settlement_rolls_back_late_failure_and_keeps_all_three_items() {
        exercise_first_launch(Some(false), true).await;
    }

    #[tokio::test]
    async fn generated_first_message_handoff_delivers_once_and_reopens_same_thread() {
        let run = async {
            let (fixture, supervisor, task) = FirstMessageFixture::new(
                std::time::Instant::now() + Duration::from_secs(3),
                Arc::new(|| true),
            )
            .unwrap();
            let message = MessageId::new(Uuid::new_v4().to_string());
            let text = "  One generated first message.\nThe exact second line stays.  ";
            let scope = fixture.scope();
            let command = ServerCommand::decode_client(&json!({
                "type":"thread.create","commandId":scope.launch_command,"threadId":scope.thread,
                "projectId":scope.project,"title":"Generated first-message fixture",
                "createdBy":"user","creationSource":"web","runtimeMode":"approval-required",
                "interactionMode":"default","branch":null,"worktreePath":null,
                "modelSelection":{"instanceId":scope.instance,"model":scope.model}
            }))
            .unwrap();
            let (_, prepared) = tokio::join!(task.run(), async {
                let reply = fixture
                    .admit(command, message.clone(), text.into())
                    .await
                    .unwrap();
                assert_eq!(reply["threadId"], scope.thread.as_str());
                assert_eq!(reply["resumed"], false);
                assert_eq!(reply["projection"]["runs"][0]["status"], "preparing");
                assert_eq!(reply["projection"]["messages"][0]["text"], text);
                assert_eq!(reply["projection"]["providerSessions"], json!([]));
                assert_eq!(reply["projection"]["providerTurns"], json!([]));
                // No transport exists before the preparing reply or through handoff.
                let seed = supervisor.handoff().await.unwrap().into_seed();
                assert_eq!(&seed.0.thread, &scope.thread);
                assert_eq!(&seed.0.message, &message);
                assert_eq!(Some(seed.0.sequence), reply["sequence"].as_u64());
                assert_eq!(seed.0.preparing, reply["projection"]);
                let effects: i64 = seed
                    .0
                    .store
                    .connection()
                    .query_row(
                        "SELECT count(*) FROM orchestration_v2_effect_outbox",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(effects, 0);
                seed
            });
            exercise_first_launch_from(prepared, text, Some(false), true, true).await;
        };
        timeout(Duration::from_secs(12), run).await.unwrap();
    }

    impl FirstMessageFixtureHandoff {
        /// Exercise the original persisted launch and the same owner received by
        /// the signed socket test; do not reconstruct a second launch fixture.
        pub(crate) async fn assert_signed_launch_completed_after_reopen(
            self,
            scope: &ClientThreadCreateScope,
            original_reply: &Value,
            message: &str,
            text: &'static str,
        ) {
            let seed = self.into_seed();
            assert_eq!(seed.0.thread, scope.thread);
            assert_eq!(seed.0.project, scope.project);
            assert_eq!(seed.0.command, scope.launch_command);
            assert_eq!(seed.0.message.as_str(), message);
            assert_eq!(Some(seed.0.sequence), original_reply["sequence"].as_u64());
            assert_eq!(seed.0.preparing, original_reply["projection"]);
            let (events, effects): (u32, u32) = seed.0.store.connection().query_row(
                "SELECT (SELECT count(*) FROM orchestration_events), (SELECT count(*) FROM orchestration_v2_effect_outbox)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).unwrap();
            assert_eq!((events, effects), (9, 0));
            exercise_first_launch_from(seed, text, Some(false), true, true).await;
        }
    }

    async fn exercise_first_launch(ack: Option<bool>, settle: bool) {
        exercise_first_launch_from(
            super::super::super::tests::seed(),
            "The bound first message",
            ack,
            settle,
            false,
        )
        .await;
    }

    async fn exercise_first_launch_from(
        seed: PreparingRootLaunchSeed,
        text: &'static str,
        ack: Option<bool>,
        settle: bool,
        generated: bool,
    ) {
        let original_thread = seed.0.thread.as_str().to_owned();
        let original_message = seed.0.message.as_str().to_owned();
        let mut grant = seed
            .release_private_root()
            .unwrap()
            .claim_private_root_start()
            .await
            .unwrap();
        let seed = &grant.released.seed.0;
        let model = seed.preparing["thread"]["modelSelection"]["model"]
            .as_str()
            .unwrap()
            .to_owned();
        let (local, remote) = duplex(4096);
        let (observed, seen) = oneshot::channel();
        let mock_model = model.clone();
        let fixture = tokio::spawn(async move {
            let (r, w) = split(remote);
            let mut wire = AcpTransport::new(BufReader::new(r), w);
            for (expected, result) in [
                (
                    "initialize",
                    json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}}),
                ),
                (
                    "session/new",
                    json!({
                       "sessionId":"fixture-launch-prompt",
                       "configOptions":[{"configId":"model","name":"Fixture","category":"model",
                           "type":"select","currentValue":mock_model,
                           "options":[{"value":mock_model,"name":"Fixture"}]}]
                    }),
                ),
            ] {
                let Some(Frame::Request { id, method, .. }) = wire.read_frame().await.unwrap()
                else {
                    panic!("expected fixture startup");
                };
                assert_eq!(method, expected);
                wire.write_frame(&Frame::Success { id, result })
                    .await
                    .unwrap();
            }
            let Some(Frame::Request {
                id,
                method,
                params: Some(params),
            }) = wire.read_frame().await.unwrap()
            else {
                panic!("expected real wire prompt");
            };
            assert_eq!(method, "session/prompt");
            assert_eq!(
                params,
                json!({
                    "sessionId":"fixture-launch-prompt",
                    "prompt":[{"type":"text","text":text}]
                })
            );
            if ack.is_some() {
                wire.write_frame(&Frame::Notification {
                    method: "session/update".into(),
                    params: Some(json!({
                        "sessionId":"fixture-launch-prompt",
                        "update":{"sessionUpdate":"agent_message_chunk",
                            "messageId":"only-reply",
                            "content":{"type":"text","text":"One actual fixture reply"}}
                    })),
                })
                .await
                .unwrap();
                // ACP v2 terminates with an Idle session update. The
                // addressed prompt result below acknowledges the request.
                wire.write_frame(&Frame::Notification {
                    method: "session/update".into(),
                    params: Some(json!({
                        "sessionId":"fixture-launch-prompt",
                        "update":{"sessionUpdate":"state_update","state":"idle",
                            "stopReason":"end_turn"}
                    })),
                })
                .await
                .unwrap();
            }
            wire.write_frame(&Frame::Success {
                id,
                result: json!({}),
            })
            .await
            .unwrap();
            observed.send(()).unwrap();
            assert!(wire.read_frame().await.unwrap().is_none());
        });
        let peer = timeout(
            Duration::from_secs(3),
            grant.open_private_root_fixture_peer(local),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            grant.read_running_prompt(&peer).is_err(),
            "no prompt before Running"
        );
        grant
            .persist_private_launch_running(&peer.binding, &model, &Timestamp::now())
            .unwrap();

        let conn = grant.released.seed.0.store.connection();
        let launch = grant.released.seed.0.command.as_str();
        conn.execute(
            "UPDATE orchestration_command_receipts SET status='rejected' WHERE command_id=?1",
            [launch],
        )
        .unwrap();
        assert!(
            grant.read_running_prompt(&peer).is_err(),
            "altered launch receipt refused"
        );
        conn.execute(
            "UPDATE orchestration_command_receipts SET status='accepted' WHERE command_id=?1",
            [launch],
        )
        .unwrap();

        let pending = grant.send_private_root_fixture_prompt(peer).await.unwrap();
        timeout(Duration::from_secs(3), seen)
            .await
            .unwrap()
            .unwrap();
        if let Some(rollback) = ack {
            let store = &pending.grant.released.seed.0.store;
            let conn = store.connection();
            if rollback {
                conn.execute_batch(
                    "CREATE TEMP TRIGGER refuse_start_ack BEFORE UPDATE ON orchestration_v2_effect_outbox
                     WHEN NEW.status='succeeded' BEGIN SELECT RAISE(ABORT,'late ack refusal'); END",
                ).unwrap();
                // Borrow the original receiver only in this test to inspect
                // the same open store after the late transaction failure.
                let mut pending = pending;
                let running = pending.frames.recv().await.unwrap();
                let reply = pending.frames.recv().await.unwrap();
                let completed = pending.frames.recv().await.unwrap();
                let terminal = pending.frames.recv().await.unwrap();
                assert!(
                    pending
                        .persist_observed_start(
                            &running,
                            &[reply, completed, terminal],
                            &mut IdAllocator::random(),
                        )
                        .is_err()
                );
                let conn = pending.grant.released.seed.0.store.connection();
                let untouched: bool = conn.query_row(
                    "SELECT NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_turns)
                     AND NOT EXISTS(SELECT 1 FROM orchestration_events WHERE event_type='provider-turn.updated')
                     AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE status='running'
                                AND attempt_count=1 AND completed_at IS NULL)",
                    [], |row| row.get(0),
                ).unwrap();
                assert!(untouched);
            } else {
                let observation = pending
                    .observe_and_ack_private_root_fixture_start()
                    .await
                    .unwrap();
                if generated {
                    let transcript = observation
                        .settle_private_root_fixture_completion()
                        .unwrap()
                        .reopen_private_completed_root()
                        .unwrap();
                    assert_eq!(transcript[0][0]["threadId"], original_thread);
                    assert_eq!(transcript[0][0]["id"], original_message);
                    assert_eq!(transcript[0][0]["text"], text);
                    assert_eq!(transcript[0][1]["text"], "One actual fixture reply");
                    assert_eq!(transcript[0].as_array().unwrap().len(), 2);
                    assert_eq!(transcript[1].as_array().unwrap().len(), 3);
                    assert_eq!(transcript[2]["threadId"], original_thread);
                    assert_eq!(transcript[2]["status"], "completed");
                } else if settle {
                    super::wire_ack::terminal::check_private_terminal_fixture(observation);
                } else {
                    let (grant, _peer, running, tail) = observation.into_settlement_parts();
                    assert_eq!(running.event.payload["ordinal"], 1);
                    assert_eq!(tail[0].body["message"]["text"], "One actual fixture reply");
                    let launch = &grant.released.seed.0;
                    let applied: bool = launch.store.connection().query_row(
                        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_turns
                                 WHERE ordinal=1 AND status='running' AND completed_at IS NULL
                                   AND json_extract(payload_json,'$.nativeThreadRef.nativeId')='fixture-launch-prompt')
                         AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE command_id=?1
                                    AND status='succeeded' AND attempt_count=1 AND lease_owner IS NULL)
                         AND (SELECT count(*) FROM orchestration_v2_projection_turn_items)=2
                         AND (SELECT count(*) FROM orchestration_v2_projection_messages)=1",
                        [grant.released.command.as_str()], |row| row.get(0),
                    ).unwrap();
                    assert!(applied);
                }
            }
        } else {
            drop(pending);
        }
        timeout(Duration::from_secs(3), fixture)
            .await
            .unwrap()
            .unwrap();
    }
}
