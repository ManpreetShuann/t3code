//! One generated bound ACP Send over an actual in-memory transport.
//! The only peer is an injected in-memory fixture; no process or network.

#![cfg(unix)]

use std::{fs::Permissions, os::unix::fs::PermissionsExt, path::Path, sync::Mutex, time::Duration};

use rusqlite::params;
use serde_json::{Map, Value, json};
use t3_native_server::{
    acp_provider_adapter::AcpProviderAdapter,
    acp_transport::{AcpTransport, Frame, ProtocolGeneration, RequestId},
    services::{
        orch_engine::{
            bound_acp_begin::{BoundAcpBeginRequest, begin_bound_acp_turn},
            bound_acp_continuation_intake::{
                BoundAcpContinuationInput, admit_bound_acp_second_send,
            },
            bound_acp_native_history::BoundAcpNativeHistoryScope,
            bound_acp_original_history::{
                BoundAcpOriginalHistory, read_bound_acp_original_history,
            },
            bound_acp_run_outcome::{BoundAcpCompletionFrames, settle_bound_acp_completion},
            bound_acp_start::BoundAcpStart,
            command::ServerCommand,
            continuation_sqlite::ContinuationRequest,
            first_send::FirstSendIds,
            first_send_sqlite::{
                FirstSendOutcome, FirstSendRequest, read_scoped_first_send_outcome,
            },
            ids::{
                CheckpointScopeId, EventId, IdAllocator, MessageId, NodeId, ProjectId,
                ProviderInstanceId, ProviderSessionId, RunAttemptId, RunId, ThreadId, Timestamp,
            },
            ingest::{
                PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope,
                TextBinding, normalize_running_provider_turn,
            },
            outbox_sqlite::SqliteOutbox,
            provider::{AdapterError, EnsureThreadInput, OpenSessionInput, ProviderAdapter},
            provider_turn_sqlite::persist_claimed_running_provider_turn,
            run_completion::RootCompletionScope,
            run_start_sqlite::RunStartTarget,
            start_ack_sqlite::acknowledge_claimed_start,
            start_claim_delivery_sqlite::StartDeliveryClaim,
        },
        orchestration::{
            db::{DATABASE_FILE, Store},
            events::EventStore,
        },
    },
};
use tokio::io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split};
use tokio::time::timeout;

const PROJECT: &str = "bound-acp-test-project";
const THREAD: &str = "bound-acp-test-thread";
const INSTANCE: &str = "bound-acp-test-instance";
const APP_SESSION: &str = "bound-acp-app-session";
const PEER_SESSION: &str = "peer-selected-session-not-app-id";
const MODEL: &str = "fixture-model";
const PROMPT: &str = "A single scoped synthetic prompt";
const RESPONSE: &str = "One bound response";
const CREATED: &str = "2026-12-06T19:00:00.000Z";

type Peer = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

async fn receive(peer: &mut Peer, method: &str) -> (RequestId, Value) {
    match peer.read_frame().await.unwrap() {
        Some(Frame::Request {
            id,
            method: actual,
            params: Some(params),
        }) => {
            assert_eq!(actual, method);
            (id, params)
        }
        _ => panic!("missing fixture request: {method}"),
    }
}

fn private_directory() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

fn seed(store: &Store, cwd: &Path) {
    let db = store.connection();
    db.execute(
        "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
         VALUES (?1,'Fixture project',?2,'[]',?3,?3)",
        params![PROJECT, cwd.to_str().unwrap(), CREATED],
    ).unwrap();
    db.execute(
        "INSERT INTO orchestration_v2_projection_threads
         (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,
          updated_at,payload_json,provider_instance_id)
         VALUES (?1,?2,'Fixture thread',?3,'approval-required','default',?4,?4,?5,?3)",
        params![
            THREAD,
            PROJECT,
            INSTANCE,
            CREATED,
            json!({"id":THREAD,"projectId":PROJECT,"providerInstanceId":INSTANCE,
                   "title":"Fixture thread","runtimeMode":"approval-required",
                   "interactionMode":"default","createdAt":CREATED,"updatedAt":CREATED,
                   "archivedAt":null,"deletedAt":null,"activeProviderThreadId":null,
                   "forkedFrom":null,"worktreePath":null})
            .to_string(),
        ],
    )
    .unwrap();
}

#[tokio::test]
async fn bound_begin_sends_one_prompt_and_reopens_the_exact_saved_outcome() {
    timeout(Duration::from_secs(8), async {
        let scratch = private_directory();
        let cwd = scratch.path().canonicalize().unwrap();
        let db_dir = private_directory();
        let store = Store::open(db_dir.path()).unwrap();
        seed(&store, &cwd);

        let (port, peer) = duplex(4096);
        let port = Mutex::new(Some(port));
        let wanted_cwd = cwd.to_str().unwrap().to_owned();
        let peer = tokio::spawn(async move {
            let (reader, writer) = split(peer);
            let mut peer = AcpTransport::new(BufReader::new(reader), writer);
            let (id, init) = receive(&mut peer, "initialize").await;
            assert_eq!(init["protocolVersion"], 2);
            peer.write_frame(&Frame::Success {
                id,
                result: json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}}),
            })
            .await
            .unwrap();
            let (id, open) = receive(&mut peer, "session/new").await;
            assert_eq!(open, json!({"cwd": wanted_cwd, "mcpServers": []}));
            peer.write_frame(&Frame::Success {
                id,
                result: json!({
                    "sessionId": PEER_SESSION,
                    "configOptions": [{
                        "configId": "model", "name": "Fixture model", "category": "model",
                        "type": "select", "currentValue": MODEL,
                        "options": [{"value": MODEL, "name":"Fixture model"}]
                    }]
                }),
            })
            .await
            .unwrap();
            let (id, prompt) = receive(&mut peer, "session/prompt").await;
            assert_eq!(prompt["sessionId"], PEER_SESSION);
            assert_eq!(prompt["prompt"], json!([{"type":"text","text":PROMPT}]));
            peer.write_frame(&Frame::Success {
                id,
                result: json!({}),
            })
            .await
            .unwrap();
            for update in [
                json!({"sessionUpdate":"agent_message_chunk","messageId":"one-reply",
                       "content":{"type":"text","text":RESPONSE}}),
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
            ] {
                peer.write_frame(&Frame::Notification {
                    method: "session/update".into(),
                    params: Some(json!({"sessionId": PEER_SESSION, "update":update})),
                })
                .await
                .unwrap();
            }
            assert!(
                peer.read_frame().await.unwrap().is_none(),
                "the exact Send must not replay"
            );
        });

        let project = ProjectId::new(PROJECT);
        let thread = ThreadId::new(THREAD);
        let instance = ProviderInstanceId::new(INSTANCE);
        let app_session = ProviderSessionId::new(APP_SESSION);
        let model_selection = Map::from_iter([
            ("instanceId".into(), json!(INSTANCE)),
            ("model".into(), json!(MODEL)),
        ]);
        let adapter = AcpProviderAdapter::with_bound_transport(
            instance.clone(),
            MODEL,
            ProtocolGeneration::V2,
            &cwd,
            move || {
                port.lock().unwrap().take().ok_or_else(|| {
                    AdapterError::new("FixtureTransportUsed", "The fixture wire is one-shot.")
                })
            },
        )
        .unwrap();
        let session = adapter
            .open_session(OpenSessionInput {
                thread_id: thread.clone(),
                provider_session_id: app_session.clone(),
                model_selection: model_selection.clone(),
                runtime_policy: Map::new(),
                rest: Map::new(),
            })
            .await
            .unwrap();
        let ready = session.provider_session();
        let idle = session
            .ensure_thread(EnsureThreadInput {
                thread_id: thread.clone(),
                model_selection: model_selection.clone(),
                runtime_policy: Map::new(),
                rest: Map::new(),
            })
            .await
            .unwrap();

        let binding = BoundAcpStart::capture(
            &project,
            &thread,
            &app_session,
            &instance,
            &cwd,
            ready,
            &idle,
        )
        .unwrap();
        assert_eq!(binding.native_session(), PEER_SESSION);
        let message = MessageId::new("bound-user-prompt");
        let run = RunId::new("bound-app-run");
        let attempt = RunAttemptId::new("bound-app-attempt");
        let root = NodeId::new("bound-app-root");
        let checkpoint_scope = CheckpointScopeId::new("bound-app-checkpoint");
        let command = ServerCommand::decode_client(&json!({
            "type":"message.dispatch","commandId":"bound-client-send","threadId":THREAD,
            "messageId":message,"createdBy":"user","creationSource":"web","text":PROMPT,
            "attachments":[],"dispatchMode":{"type":"start_immediately"}
        }))
        .unwrap();
        let outbox = SqliteOutbox::new(
            rusqlite::Connection::open(db_dir.path().join(DATABASE_FILE)).unwrap(),
        );
        let request = || BoundAcpBeginRequest {
            command: &command,
            message: &message,
            run: &run,
            attempt: &attempt,
            root: &root,
            checkpoint_scope: &checkpoint_scope,
            model: &model_selection,
            worker_id: "bound-test-owner",
        };
        let mut ids = IdAllocator::random();
        let prepared = begin_bound_acp_turn(
            &store,
            &outbox,
            &binding,
            &adapter,
            session.as_ref(),
            request(),
            &mut ids,
        )
        .await
        .unwrap();
        let (delivery, lease) = prepared.into_parts();
        assert_eq!(delivery.native_session(), PEER_SESSION);
        let provider_turn = delivery.provider_turn().clone();

        let mut frames = session.subscribe();
        session
            .start_turn(delivery.into_turn_input())
            .await
            .unwrap();
        let running = frames.recv().await.unwrap();
        let at = Timestamp::new(
            running.field("providerTurn").unwrap()["startedAt"]
                .as_str()
                .unwrap(),
        );
        let target = RunStartTarget {
            thread: &thread,
            run: &run,
            attempt: &attempt,
            root_node: &root,
            provider_thread: binding.provider_thread(),
            provider_session: &app_session,
            instance: &instance,
            driver: "acp",
        };
        let running_fact = normalize_running_provider_turn(
            TextBinding {
                thread: &thread,
                run: &run,
                node: &root,
                driver: "acp",
                instance: &instance,
                provider_thread: Some(binding.provider_thread()),
                provider_turn: Some(&provider_turn),
            },
            &instance,
            &running,
            ProviderTurnUpdateScope {
                attempt: &attempt,
                ordinal: 1,
                native_turn_id: None,
                native_thread_id: Some(PEER_SESSION),
                pending: PendingNativeInputCounts {
                    requests: 0,
                    nodes: 0,
                    turn_items: 0,
                },
            },
            ProviderTurnEventStamp {
                event_id: EventId::new("bound-fixture-running"),
                raw_event_id: None,
                occurred_at: at,
            },
        )
        .unwrap();
        let claim = StartDeliveryClaim {
            effect: &lease.id,
            worker_id: "bound-test-owner",
            claim_attempt_count: lease.attempt_count,
        };
        persist_claimed_running_provider_turn(
            &store,
            &claim,
            &target,
            &provider_turn,
            PEER_SESSION,
            &running_fact,
        )
        .unwrap();
        let start_ack = Timestamp::new(
            jiff::Timestamp::now()
                .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string(),
        );
        acknowledge_claimed_start(&store, &target, &lease, &provider_turn, &start_ack).unwrap();

        let reply = frames.recv().await.unwrap();
        let provider = frames.recv().await.unwrap();
        let terminal = frames.recv().await.unwrap();
        let root_scope = RootCompletionScope {
            thread: &thread,
            run: &run,
            attempt: &attempt,
            root_node: &root,
            provider_thread: binding.provider_thread(),
            provider_turn: &provider_turn,
            checkpoint_scope: &checkpoint_scope,
            instance: &instance,
            driver: "acp",
        };
        let completion = || BoundAcpCompletionFrames {
            running: &running,
            reply: &reply,
            provider: &provider,
            terminal: &terminal,
        };
        store
            .connection()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_final_item
             BEFORE INSERT ON orchestration_v2_projection_turn_items
             WHEN NEW.type = 'assistant_message'
             BEGIN SELECT RAISE(ABORT,'injected failure'); END;",
            )
            .unwrap();
        assert!(
            settle_bound_acp_completion(
                &store,
                &binding,
                session.as_ref(),
                &root_scope,
                completion(),
                &mut ids,
            )
            .is_err()
        );
        let assistant_rows: i64 = store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM orchestration_v2_projection_messages WHERE role='assistant'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            assistant_rows, 0,
            "failed assistant item rolls back final message"
        );
        store
            .connection()
            .execute_batch("DROP TRIGGER reject_final_item")
            .unwrap();

        let settlement = settle_bound_acp_completion(
            &store,
            &binding,
            session.as_ref(),
            &root_scope,
            completion(),
            &mut ids,
        )
        .unwrap();
        let saved_item = settlement
            .iter()
            .find(|stored| {
                stored.event.kind.as_str() == "turn-item.updated"
                    && stored.event.payload["type"] == "assistant_message"
            })
            .expect("commit the real assistant item with the root")
            .event
            .payload
            .clone();
        assert_eq!(saved_item["text"], RESPONSE);
        assert_eq!(saved_item["streaming"], false);

        assert!(
            begin_bound_acp_turn(
                &store,
                &outbox,
                &binding,
                &adapter,
                session.as_ref(),
                request(),
                &mut ids,
            )
            .await
            .is_err(),
            "the settled Start cannot be claimed again"
        );
        drop(outbox);
        drop(store);
        let store = Store::open(db_dir.path()).unwrap();
        let accepted = Timestamp::new(
            store
                .connection()
                .query_row(
                    "SELECT accepted_at FROM orchestration_command_receipts WHERE command_id=?1",
                    [command.command_id().as_str()],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
        );
        let restored_request = || FirstSendRequest {
            thread: &thread,
            message: &message,
            target: FirstSendIds {
                run: &run,
                attempt: &attempt,
                root: &root,
                provider_thread: binding.provider_thread(),
                checkpoint_scope: &checkpoint_scope,
                instance: &instance,
            },
            provider_template: binding.idle(),
            model: &model_selection,
            accepted_at: &accepted,
        };
        let outcome =
            read_scoped_first_send_outcome(&store, &project, &command, restored_request()).unwrap();
        assert!(
            matches!(outcome, Some(FirstSendOutcome::Completed { reply, .. }) if reply == RESPONSE)
        );
        let item_after_reopen: String = store
            .connection()
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND type='assistant_message'",
                [thread.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&item_after_reopen).unwrap(),
            saved_item
        );
        let scope = || BoundAcpNativeHistoryScope {
            project: &project,
            thread: &thread,
            command: command.command_id(),
        };
        let BoundAcpOriginalHistory::Completed(page) = read_bound_acp_original_history(
            &store,
            scope(),
            &binding,
            &command,
            restored_request(),
        )
        .unwrap() else {
            panic!("only the complete original local timeline is valid here");
        };
        let wire = serde_json::to_value(page).unwrap();
        assert_eq!(wire["items"][0]["position"], 0);
        assert_eq!(wire["items"][1]["position"], 1);
        assert_eq!(wire["items"][1]["visibility"], "local");
        assert_eq!(wire["items"][1]["sourceThreadId"], thread.as_str());
        assert_eq!(wire["items"][1]["sourceItemId"], saved_item["id"]);
        assert_eq!(wire["items"][1]["item"], saved_item);
        assert_eq!(wire["nextCursor"], Value::Null);
        assert_eq!(wire["hasMoreHistory"], false);
        assert_eq!(
            wire["snapshotSequence"],
            EventStore::new(&store)
                .latest_agent_sequence(Some(thread.as_str()))
                .unwrap()
        );
        let second_msg = MessageId::new("bound-acp-message-two");
        let second_run = RunId::new("bound-acp-run-two");
        let second_attempt = RunAttemptId::new("bound-acp-attempt-two");
        let second_root = NodeId::new("bound-acp-root-two");
        let second_checkpoint = CheckpointScopeId::new("bound-acp-checkpoint-two");
        let second_at = Timestamp::now();
        let second_command = ServerCommand::decode_client(&json!({
            "type":"message.dispatch","commandId":"bound-acp-send-two",
            "threadId":thread,"messageId":second_msg,
            "createdBy":"user","creationSource":"web",
            "text":"Second owned turn", "attachments":[],
            "dispatchMode":{"type":"start_immediately"}
        }))
        .unwrap();
        let second_request = || ContinuationRequest {
            project: &project,
            thread: &thread,
            message: &second_msg,
            target: FirstSendIds {
                run: &second_run,
                attempt: &second_attempt,
                root: &second_root,
                provider_thread: binding.provider_thread(),
                checkpoint_scope: &second_checkpoint,
                instance: &instance,
            },
            prior_run: &run,
            prior_ordinal: 1,
            model: &model_selection,
            accepted_at: &second_at,
        };
        let second_input = || BoundAcpContinuationInput {
            binding: &binding,
            live: session.as_ref(),
            first_command: &command,
            first: restored_request(),
            second_command: &second_command,
            second: second_request(),
        };
        store.connection().execute_batch(
            "CREATE TEMP TRIGGER reject_second_projection
             BEFORE INSERT ON orchestration_v2_projection_runs
             WHEN NEW.ordinal = 2
             BEGIN SELECT RAISE(ABORT,'injected failure'); END;",
        ).unwrap();
        assert!(admit_bound_acp_second_send(&store, &second_input(), &mut ids).is_err());
        let untouched: (String, i64) = store.connection().query_row(
            "SELECT status, (SELECT count(*) FROM orchestration_command_receipts WHERE command_id=?2)
             FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
            [format!("effect:checkpoint.capture:{run}"), second_command.command_id().as_str().to_owned()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(untouched, ("pending".to_owned(), 0), "a late write failure rolls back both staged receipt and checkpoint cancellation");
        store.connection().execute_batch("DROP TRIGGER reject_second_projection").unwrap();
        let staged = admit_bound_acp_second_send(&store, &second_input(), &mut ids).unwrap();
        assert!(staged.result.committed);
        assert_eq!(staged.result.stored_events.len(), 7);
        assert_eq!(staged.cancelled_effect_ids.len(), 1);
        assert_eq!(staged.result.stored_events[1].event.payload["ordinal"], 2);
        assert_eq!(
            staged.result.stored_events[4].event.payload["cwd"],
            binding.cwd()
        );
        assert_eq!(staged.result.stored_events[6].event.payload["ordinal"], 3);
        assert!(admit_bound_acp_second_send(&store, &second_input(), &mut ids).is_err());
        let starts: i64 = store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM orchestration_v2_effect_outbox
             WHERE thread_id=?1 AND status='pending' AND effect_type='provider-turn.start'",
                [thread.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(starts, 1, "one staged Start, no replay");
        drop(session);
        peer.await.unwrap();
    })
    .await
    .expect("the fixed bound ACP exchange must finish within its deadline");
}
