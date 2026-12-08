//! One owned bound ACP Send and settlement, then a staged second Start.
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
            bound_acp_begin::BoundAcpBeginRequest,
            bound_acp_continuation_intake::{
                BoundAcpContinuationInput, admit_bound_acp_second_send,
            },
            bound_acp_continuation_outcome::settle_bound_acp_continuation_completion,
            bound_acp_continuation_prepare::{
                BoundAcpContinuationPreparation, prepare_bound_acp_continuation,
            },
            bound_acp_continuation_running::persist_bound_acp_continuation_running,
            bound_acp_continuation_start::prepare_bound_acp_continuation_start,
            bound_acp_dispatch::dispatch_bound_acp_turn,
            bound_acp_finalize::{BoundAcpFinalizePoll, BoundAcpFinalizer},
            bound_acp_route_status::{
                BoundAcpRouteStatus, OwnedBoundAcpRouteStatus, read_bound_acp_route_status,
            },
            bound_acp_run_outcome::BoundAcpCompletionFrames,
            bound_acp_start::BoundAcpStart,
            bound_acp_two_turn_history::{
                read_bound_acp_two_turn_history, read_bound_acp_two_turn_original_history,
            },
            command::ServerCommand,
            continuation_sqlite::ContinuationRequest,
            effect::EffectStatus,
            first_send::FirstSendIds,
            first_send_sqlite::FirstSendRequest,
            ids::{
                CheckpointScopeId, EffectId, IdAllocator, MessageId, NodeId, ProjectId,
                ProviderInstanceId, ProviderSessionId, RunAttemptId, RunId, ThreadId, Timestamp,
            },
            ingest::ProviderTurnEventStamp,
            outbox::{ClaimRequest, Outbox},
            outbox_sqlite::SqliteOutbox,
            provider::{AdapterError, EnsureThreadInput, OpenSessionInput, ProviderAdapter},
            run_start_sqlite::RunStartTarget,
            start_ack_sqlite::acknowledge_claimed_start,
        },
        orchestration::db::{DATABASE_FILE, Store},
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
const SECOND_PROMPT: &str = "A second scoped prompt, prepared but not sent";
const SUFFIX: &str = "\nThe rest comes from two more chunks.";
const PREFIX_UNIT: &str = "🦀";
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
                   "historyOrigin":"native","modelSelection":{"instanceId":INSTANCE,"model":MODEL},
                   "archivedAt":null,"deletedAt":null,"activeProviderThreadId":null,
                   "forkedFrom":null,"worktreePath":null})
            .to_string(),
        ],
    )
    .unwrap();
}

#[tokio::test]
async fn same_owned_peer_handles_two_prompts_and_both_replies_commit() {
    timeout(Duration::from_secs(8), async {
        let scratch = private_directory();
        let cwd = scratch.path().canonicalize().unwrap();
        let db_dir = private_directory();
        let store = Store::open(db_dir.path()).unwrap();
        seed(&store, &cwd);

        let (port, peer) = duplex(4096);
        let port = Mutex::new(Some(port));
        let wanted_cwd = cwd.to_str().unwrap().to_owned();
        let (release, remaining) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let mut remaining = Some(remaining);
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
            let first_chunk = PREFIX_UNIT.repeat(150);
            for (index, part) in [first_chunk.as_str(), "\nThe rest comes", " from two more chunks."].into_iter().enumerate() {
                let update = json!({"sessionUpdate":"agent_message_chunk","messageId":"one-reply",
                       "content":{"type":"text","text":part}});
                peer.write_frame(&Frame::Notification {
                    method: "session/update".into(),
                    params: Some(json!({"sessionId": PEER_SESSION, "update":update})),
                })
                .await
                .unwrap();
                if index == 0 {
                    // Prevent terminal from racing the observer's pending-state read.
                    remaining.take().unwrap().await.unwrap();
                }
            }
            peer.write_frame(&Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({"sessionId": PEER_SESSION,
                    "update":{"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}})),
            })
            .await
            .unwrap();
            let (id, second) = receive(&mut peer, "session/prompt").await;
            assert_eq!(second["sessionId"], PEER_SESSION);
            assert_eq!(second["prompt"], json!([{"type":"text","text":SECOND_PROMPT}]));
            peer.write_frame(&Frame::Success {id,result:json!({})}).await.unwrap();
            // The app projection clock must advance on a terminal event
            // even when the provider actually used more than one tick.
            tokio::time::sleep(Duration::from_millis(15)).await;
            peer.write_frame(&Frame::Notification {
                method:"session/update".into(),
                params:Some(json!({"sessionId":PEER_SESSION,"update":{
                    "sessionUpdate":"agent_message_chunk","messageId":"second-reply",
                    "content":{"type":"text","text":"Confirmed second reply."}
                }})),
            }).await.unwrap();
            peer.write_frame(&Frame::Notification {
                method:"session/update".into(),
                params:Some(json!({"sessionId":PEER_SESSION,"update":{
                    "sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"
                }})),
            }).await.unwrap();
            assert!(peer.read_frame().await.unwrap().is_none(), "neither prompt may replay");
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
        let mut tap = session.subscribe();
        let owned = dispatch_bound_acp_turn(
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
        let mut finalizer = BoundAcpFinalizer::new(owned).unwrap();
        let _ = tap.recv().await.unwrap(); // Running, durably recorded by dispatch.
        let hint = tap.recv().await.unwrap();
        assert_eq!(hint.kind.as_str(), "bound_acp.preview_prefix");
        assert!(matches!(finalizer.poll(&store, &mut ids).unwrap(), BoundAcpFinalizePoll::Pending));
        let hint_text = PREFIX_UNIT.repeat(128);
        assert_eq!(finalizer.preview_prefix(), Some(hint_text.as_str()));
        assert_eq!(hint_text.len(), 512);
        let accepted = Timestamp::new(
            store.connection().query_row(
                "SELECT accepted_at FROM orchestration_command_receipts WHERE command_id=?1",
                [command.command_id().as_str()],
                |row| row.get::<_, String>(0),
            ).unwrap(),
        );
        let read_request = || FirstSendRequest {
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
        assert_eq!(
            read_bound_acp_route_status(&store, &binding, &command, read_request(), None).unwrap(),
            BoundAcpRouteStatus::Unconfirmed,
            "SQLite alone cannot prove that an ACP owner is still running"
        );
        let live = OwnedBoundAcpRouteStatus {
            route: finalizer.running().stop_route(),
            command: command.command_id(),
            stopping: false,
            prefix: Some(hint_text.as_str()),
        };
        assert_eq!(
            read_bound_acp_route_status(&store, &binding, &command, read_request(), Some(live)).unwrap(),
            BoundAcpRouteStatus::Running { prefix: Some(hint_text) }
        );
        assert_eq!(
            store.connection().query_row(
                "SELECT count(*) FROM orchestration_v2_projection_messages WHERE run_id=?1 AND role='assistant'",
                [run.as_str()],
                |row| row.get::<_, i64>(0),
            ).unwrap(),
            0,
            "the running prefix is not a durable assistant message",
        );
        release.send(()).unwrap();

        loop {
            match finalizer.poll(&store, &mut ids).unwrap() {
                BoundAcpFinalizePoll::Pending => tokio::task::yield_now().await,
                BoundAcpFinalizePoll::Completed(events) => {
                    assert!(!events.is_empty());
                    break;
                }
                BoundAcpFinalizePoll::Interrupted(_) => panic!("peer sent an ordinary EndTurn"),
            }
        }
        assert_eq!(finalizer.preview_prefix(), None);
        for _ in 0..3 {
            let event = tap.recv().await.unwrap();
            assert_ne!(event.kind.as_str(), "bound_acp.preview_prefix");
        }
        assert!(matches!(tap.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)));
        assert!(
            dispatch_bound_acp_turn(
                &store, &outbox, &binding, &adapter, session.as_ref(), request(), &mut ids,
            )
            .await.is_err(),
            "the completed command must not send another prompt",
        );
        drop(outbox);
        drop(store);
        let store = Store::open(db_dir.path()).unwrap();
        let outcome =
            read_bound_acp_route_status(&store, &binding, &command, read_request(), None).unwrap();
        assert!(
            matches!(outcome, BoundAcpRouteStatus::Completed { reply, .. }
                if reply == format!("{}{SUFFIX}", PREFIX_UNIT.repeat(150)))
        );
        let outbox = SqliteOutbox::new(
            rusqlite::Connection::open(db_dir.path().join(DATABASE_FILE)).unwrap(),
        );
        let second_message = MessageId::new("bound-second-prompt");
        let second_run = RunId::new("bound-second-run");
        let second_attempt = RunAttemptId::new("bound-second-attempt");
        let second_root = NodeId::new("bound-second-root");
        let second_checkpoint = CheckpointScopeId::new("bound-second-checkpoint");
        let second_command = ServerCommand::decode_client(&json!({
            "type":"message.dispatch","commandId":"bound-second-send","threadId":THREAD,
            "messageId":second_message,"createdBy":"user","creationSource":"web","text":SECOND_PROMPT,
            "attachments":[],"dispatchMode":{"type":"start_immediately"}
        }))
        .unwrap();
        let second_at = Timestamp::now();
        let second = BoundAcpContinuationInput {
            binding: &binding,
            live: session.as_ref(),
            first_command: &command,
            first: read_request(),
            second_command: &second_command,
            second: ContinuationRequest {
                project: &project,
                thread: &thread,
                message: &second_message,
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
            },
        };
        let staged = admit_bound_acp_second_send(&store, &second, &mut ids).unwrap();
        assert_eq!(staged.result.stored_events.len(), 7);
        assert_eq!(staged.cancelled_effect_ids.len(), 1);
        assert!(admit_bound_acp_second_send(&store, &second, &mut ids).is_err());
        let effect = EffectId::new(format!(
            "effect:{}:provider-turn.start:{second_run}",
            second_command.command_id()
        ));
        let claim = ClaimRequest {
            worker_id: "bound-test-owner".to_owned(),
            ..ClaimRequest::default()
        };
        assert!(
            outbox
                .claim_fresh_scoped_start(&claim, &effect, second_command.command_id(), &thread, &run)
                .await
                .is_err(),
            "the first run cannot claim the second Start"
        );
        let lease = outbox
            .claim_fresh_scoped_start(&claim, &effect, second_command.command_id(), &thread, &second_run)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.attempt_count, 1);
        assert_eq!(lease.status, EffectStatus::Running);
        assert_eq!(lease.lease_owner.as_deref(), Some(claim.worker_id.as_str()));
        assert!(
            outbox
                .claim_fresh_scoped_start(&claim, &effect, second_command.command_id(), &thread, &second_run)
                .await
                .unwrap()
                .is_none(),
            "the exact Start cannot claim a second generation"
        );
        let mut wrong_lease = lease.clone();
        wrong_lease.lease_owner = Some("alternate-owner".to_owned());
        let start_at = Timestamp::now();
        assert!(
            prepare_bound_acp_continuation_start(&store, &second, &wrong_lease, &start_at, &mut ids)
                .is_err()
        );
        assert!(!prepare_bound_acp_continuation_start(&store, &second, &lease, &start_at, &mut ids)
            .unwrap()
            .is_empty());
        assert!(
            prepare_bound_acp_continuation_start(&store, &second, &lease, &start_at, &mut ids)
                .is_err(),
            "prepared local Start cannot append a duplicate event group"
        );
        let prepare = |lease| {
            prepare_bound_acp_continuation(
                &store,
                &adapter,
                BoundAcpContinuationPreparation {
                    predecessor: finalizer.running(),
                    first_command: &command,
                    first: read_request(),
                    command: &second_command,
                    request: &second.second,
                    lease,
                },
            )
        };
        assert!(prepare(&wrong_lease).is_err());
        let (live, turn, provider_turn) = prepare(&lease).unwrap().into_parts();
        assert!(std::ptr::eq(live, session.as_ref()));
        assert_eq!(turn.thread_id, thread);
        assert_eq!(turn.run_id, second_run);
        assert_eq!(turn.attempt_id, second_attempt);
        assert_eq!(turn.root_node_id, second_root);
        assert_eq!(turn.run_ordinal, 2);
        assert_eq!(turn.provider_turn_ordinal, 2);
        assert_eq!(turn.message["text"], SECOND_PROMPT);
        assert_eq!(turn.message["messageId"], second_message.as_str());
        assert_eq!(provider_turn.as_str(), format!("acp-text-turn:{second_attempt}:2"));
        assert_eq!(
            store.connection().query_row(
                "SELECT count(*) FROM orchestration_v2_projection_provider_turns WHERE provider_turn_id=?1",
                [provider_turn.as_str()],
                |row| row.get::<_, i64>(0),
            ).unwrap(),
            0,
            "local preparation neither sends a frame nor records a second provider observation"
        );
        assert_eq!(outbox.get(&effect).await.unwrap(), Some(lease.clone()));
        let scoped = BoundAcpContinuationPreparation {
            predecessor: finalizer.running(), first_command: &command, first: read_request(),
            command: &second_command, request: &second.second, lease: &lease,
        };
        let mut second_frames = live.subscribe();
        live.start_turn(turn).await.unwrap();
        let running = second_frames.recv().await.unwrap();
        let observed_at = Timestamp::now();
        let recorded = persist_bound_acp_continuation_running(
            &store, &adapter, &scoped, &running,
            ProviderTurnEventStamp { event_id: ids.next_event_id(), raw_event_id: None, occurred_at: observed_at }
        ).unwrap();
        assert_eq!(recorded.event.payload["ordinal"], 2);
        acknowledge_claimed_start(
            &store, &RunStartTarget {
                thread: &thread, run: &second_run, attempt: &second_attempt,
                root_node: &second_root, provider_thread: binding.provider_thread(),
                provider_session: binding.session(), instance: &instance, driver: "acp",
            },
            &lease, &provider_turn, &Timestamp::now(),
        ).unwrap();
        let reply = second_frames.recv().await.unwrap();
        let provider = second_frames.recv().await.unwrap();
        let terminal = second_frames.recv().await.unwrap();
        assert_eq!(reply.kind.as_str(), "message.updated", "second reply frame kind");
        assert_eq!(provider.kind.as_str(), "provider_turn.updated", "second provider frame kind");
        assert_eq!(terminal.kind.as_str(), "turn.terminal", "second terminal frame kind");
        let frames = || BoundAcpCompletionFrames { running:&running, reply:&reply, provider:&provider, terminal:&terminal };
        let events = settle_bound_acp_continuation_completion(&store, &scoped, frames(), &mut ids).unwrap();
        assert_eq!(events[1].event.payload["ordinal"], 4);
        assert_eq!(events[1].event.payload["text"], "Confirmed second reply.");
        assert!(settle_bound_acp_continuation_completion(&store, &scoped, frames(), &mut ids).is_err());
        let (runs, items, second_reply): (i64, i64, String) = store.connection().query_row(
            "SELECT
                (SELECT COUNT(*) FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status='completed'),
                (SELECT COUNT(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1),
                (SELECT json_extract(payload_json,'$.text') FROM orchestration_v2_projection_messages
                   WHERE thread_id=?1 AND run_id=?2 AND role='assistant')",
            [thread.as_str(), second_run.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!((runs, items, second_reply.as_str()), (2, 4, "Confirmed second reply."));
        let native = read_bound_acp_two_turn_history(&store, &second).unwrap();
        let original = read_bound_acp_two_turn_original_history(&store, &second).unwrap();
        assert_eq!(original.snapshot_sequence, native.snapshot_sequence);
        for (position, visible) in original.items.iter().enumerate() {
            assert_eq!(visible.position, position as u64);
            assert_eq!(visible.source_thread_id, thread);
            assert_eq!(visible.visibility, "local");
            let raw: String = store.connection().query_row(
                "SELECT payload_json FROM orchestration_v2_projection_turn_items
                 WHERE thread_id=?1 AND turn_item_id=?2",
                params![thread.as_str(), visible.source_item_id.as_str()],
                |row| row.get(0),
            ).unwrap();
            assert_eq!(visible.item, serde_json::from_str::<Value>(&raw).unwrap());
            assert_eq!(visible.item["ordinal"], position as u64 + 1);
        }
        assert_eq!(original.items[3].item["text"], "Confirmed second reply.");
        store.connection().execute(
            "INSERT INTO orchestration_v2_turn_item_positions(thread_id,turn_item_id,ordinal)
             VALUES (?1,'unproved-extra-item',1000)",
            [thread.as_str()],
        ).unwrap();
        assert!(read_bound_acp_two_turn_original_history(&store, &second).is_err());
        assert!(read_bound_acp_two_turn_history(&store, &second).is_ok(),
            "the native pair endpoint must retain its preexisting proof and shape");

        drop(finalizer);
        drop(session);
        peer.await.unwrap();
    })
    .await
    .expect("the fixed bound ACP exchange must finish within its deadline");
}
