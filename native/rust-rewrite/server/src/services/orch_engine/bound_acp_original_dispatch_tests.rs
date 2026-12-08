//! Acceptance of the original dispatch command through the actual bound owner.
use std::{sync::Mutex, time::Duration};

use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value, json};
use tokio::{
    io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split},
    sync::oneshot,
    task::{LocalSet, spawn_local},
    time::{sleep, timeout},
};
use uuid::Uuid;

use super::{
    bound_acp_actor::{
        new_original_dispatch_event_shell_owner, new_original_dispatch_stopped_event_shell_owner,
    },
    bound_acp_native_history::BoundAcpNativeHistory,
    bound_acp_owned_store::BoundAcpOwnedStore,
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    dormant_shell_owner::DormantShellOwner,
    ids::{CommandId, ProviderSessionId, ThreadId},
    provider::{AdapterError, EnsureThreadInput, OpenSessionInput, ProviderAdapter},
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    acp_transport::{AcpTransport, Frame, ProtocolGeneration, RequestId},
};

const PROMPT: &str = "Check the original dispatch.";
const REPLY: &str = "The original command replied.";
const NATIVE_SESSION: &str = "generated-original-dispatch-peer";
type Peer = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

async fn request(peer: &mut Peer, expected: &str) -> (RequestId, Value) {
    let Some(Frame::Request {
        id,
        method,
        params: Some(params),
    }) = peer.read_frame().await.unwrap()
    else {
        panic!("expected one synthetic {expected}");
    };
    assert_eq!(method, expected);
    (id, params)
}

async fn success(peer: &mut Peer, id: RequestId, result: Value) {
    peer.write_frame(&Frame::Success { id, result })
        .await
        .unwrap();
}

async fn update(peer: &mut Peer, update: Value) {
    peer.write_frame(&Frame::Notification {
        method: "session/update".to_owned(),
        params: Some(json!({"sessionId":NATIVE_SESSION,"update":update})),
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn original_dispatch_preserves_caller_message_receipt_and_never_redelivers() {
    timeout(
        Duration::from_secs(8),
        LocalSet::new().run_until(async {
            let shell = DormantShellOwner::new().unwrap();
            let instance = shell.provider_instance().clone();
            let model = shell.model();
            let project = shell.project_id().clone();
            let thread = ThreadId::new(Uuid::new_v4().to_string());
            let create_id = Uuid::new_v4().to_string();
            let approved = CommandId::new(Uuid::new_v4().to_string());
            let message = Uuid::new_v4().to_string();
            let model_selection = Map::from_iter([
                ("instanceId".into(), json!(instance.as_str())),
                ("model".into(), json!(model)),
            ]);
            let created = ServerCommand::decode_client(&json!({
                "type":"thread.create","commandId":create_id,"projectId":project.as_str(),
                "threadId":thread.as_str(),"title":"Original dispatch thread",
                "createdBy":"user","creationSource":"web","modelSelection":model_selection,
                "runtimeMode":"approval-required","interactionMode":"default",
                "branch":null,"worktreePath":null
            }))
            .unwrap();
            let created_at = shell.dispatch_thread_create(&created).unwrap();
            let owned =
                BoundAcpOwnedStore::from_event_shell_seed(shell.into_bound_seed(&thread).unwrap())
                    .unwrap();
            let db_path = owned.store().connection().path().unwrap().to_owned();
            let expected_cwd = owned.cwd().to_str().unwrap().to_owned();
            let (wire, other) = duplex(4096);
            let wire = Mutex::new(Some(wire));
            let (finish, hold) = oneshot::channel();
            let (eof, closed) = oneshot::channel();
            let peer = tokio::spawn(async move {
                let (reader, writer) = split(other);
                let mut peer = AcpTransport::new(BufReader::new(reader), writer);
                let (id, init) = request(&mut peer, "initialize").await;
                assert_eq!(init["protocolVersion"], 2);
                success(
                    &mut peer,
                    id,
                    json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}}),
                )
                .await;
                let (id, open) = request(&mut peer, "session/new").await;
                assert_eq!(open, json!({"cwd":expected_cwd,"mcpServers":[]}));
                success(&mut peer,id,json!({
                    "sessionId":NATIVE_SESSION,
                    "configOptions":[{"configId":"model","name":"Fixture","category":"model",
                    "type":"select","currentValue":model,"options":[{"value":model,"name":"Fixture"}]}]
                })).await;
                let (id, prompt) = request(&mut peer, "session/prompt").await;
                assert_eq!(prompt["sessionId"], NATIVE_SESSION);
                assert_eq!(prompt["prompt"], json!([{"type":"text","text":PROMPT}]));
                success(&mut peer, id, json!({})).await;
                hold.await.unwrap();
                update(&mut peer, json!({
                    "sessionUpdate":"agent_message_chunk","messageId":"generated-native-reply",
                    "content":{"type":"text","text":REPLY}
                })).await;
                update(&mut peer,json!({
                    "sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"
                })).await;
                assert!(peer.read_frame().await.unwrap().is_none(), "extra prompt or control");
                eof.send(()).unwrap();
            });
            let adapter = AcpProviderAdapter::with_bound_transport(
                instance.clone(),
                model,
                ProtocolGeneration::V2,
                owned.cwd(),
                move || {
                    wire.lock().unwrap().take().ok_or_else(|| {
                        AdapterError::new("FixtureTransportUsed", "The fixture is one-shot.")
                    })
                },
            )
            .unwrap();
            let session = ProviderSessionId::new(Uuid::new_v4().to_string());
            let live = adapter.open_session(OpenSessionInput {
                thread_id: thread.clone(),
                provider_session_id: session.clone(),
                model_selection: model_selection.clone(),
                runtime_policy: Map::new(),
                rest: Map::new(),
            }).await.unwrap();
            let idle = live.ensure_thread(EnsureThreadInput {
                thread_id: thread.clone(),
                model_selection: model_selection.clone(),
                runtime_policy: Map::new(),
                rest: Map::new(),
            }).await.unwrap();
            let binding = BoundAcpStart::capture(
                &project, &thread, &session, &instance, owned.cwd(), live.provider_session(), &idle,
            ).unwrap();
            let (owner, task) = new_original_dispatch_event_shell_owner(
                owned, binding, adapter, live, closed, (approved.clone(), model_selection),
            ).unwrap();
            let task = spawn_local(task);

            let command = |id: &str, thread_id: &str, message_id: &str, text: &str| {
                ServerCommand::decode_client(&json!({
                    "type":"message.dispatch","commandId":id,"threadId":thread_id,"messageId":message_id,
                    "createdBy":"user","creationSource":"web","text":text,
                    "attachments":[],"dispatchMode":{"type":"start_immediately"}
                })).unwrap()
            };
            let foreign = Uuid::new_v4().to_string();
            let exact = || command(approved.as_str(), thread.as_str(), &message, PROMPT);
            assert!(owner.dispatch_original_message(command(
                approved.as_str(), &foreign, &message, PROMPT
            )).await.is_err());
            assert!(owner.dispatch_original_message(command(
                &foreign, thread.as_str(), &message, PROMPT
            )).await.is_err());

            let sequence = owner.dispatch_original_message(exact()).await.unwrap();
            assert!(sequence > created_at);
            {
                // Observe the durable receipt and authored message through an
                // independent read-only handle, while the peer withholds terminal.
                let read = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
                let persisted: (u64, String, String) = read.query_row(
                    "SELECT receipt.result_sequence,message.message_id,json_extract(message.payload_json,'$.text')
                       FROM orchestration_command_receipts receipt
                       JOIN orchestration_events event ON event.sequence=receipt.result_sequence
                       JOIN orchestration_v2_projection_messages message ON message.thread_id=receipt.aggregate_id
                      WHERE receipt.command_id=?1 AND receipt.aggregate_kind='thread'
                        AND receipt.aggregate_id=?2 AND receipt.command_type='message.dispatch'
                        AND receipt.status='accepted' AND receipt.error IS NULL
                        AND event.command_id=receipt.command_id AND message.role='user'",
                    params![approved.as_str(),thread.as_str()],
                    |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
                ).unwrap();
                assert_eq!(persisted,(sequence,message.clone(),PROMPT.to_owned()));
            }
            assert_eq!(owner.dispatch_original_message(exact()).await.unwrap(), sequence);
            assert!(owner.dispatch_original_message(command(
                approved.as_str(), thread.as_str(), &message, "Different text",
            )).await.is_err());
            assert!(owner.dispatch_original_message(command(
                approved.as_str(), thread.as_str(), &foreign, PROMPT,
            )).await.is_err());

            finish.send(()).unwrap();
            let actual = loop {
                match owner.history(&approved).await.unwrap() {
                    BoundAcpNativeHistory::Completed(turn) => break turn,
                    BoundAcpNativeHistory::Pending => sleep(Duration::from_millis(10)).await,
                    unexpected => panic!("invalid original history: {unexpected:?}"),
                }
            };
            assert_eq!(actual.ordinal,1);
            assert_eq!(actual.command_id,approved);
            assert_eq!(actual.text,PROMPT);
            assert_eq!(actual.reply,REPLY);
            assert_eq!(owner.dispatch_original_message(exact()).await.unwrap(), sequence);
            drop(owner);
            peer.await.unwrap();
            let reopened = task.await.unwrap().unwrap();
            assert!(reopened.turn() == &actual);
        }),
    )
    .await
    .expect("bounded original dispatch acceptance");
}

#[tokio::test]
async fn original_stopped_reopen_requires_peer_eof_and_returns_only_exact_stop_evidence() {
    const PREFIX: &str = "This provisional assistant prefix must not enter stopped history.";
    timeout(Duration::from_secs(8), LocalSet::new().run_until(async {
        let shell = DormantShellOwner::new().unwrap();
        let instance = shell.provider_instance().clone();
        let model = shell.model();
        let project = shell.project_id().clone();
        let thread = ThreadId::new(Uuid::new_v4().to_string());
        let send_id = CommandId::new(Uuid::new_v4().to_string());
        let stop_id = CommandId::new(Uuid::new_v4().to_string());
        let model_selection = Map::from_iter([
            ("instanceId".into(), json!(instance.as_str())),
            ("model".into(), json!(model)),
        ]);
        let create = ServerCommand::decode_client(&json!({
            "type":"thread.create","commandId":Uuid::new_v4().to_string(),"projectId":project.as_str(),
            "threadId":thread.as_str(),"title":"Generated stopped reopen thread","createdBy":"user",
            "creationSource":"web","modelSelection":model_selection,"runtimeMode":"approval-required",
            "interactionMode":"default","branch":null,"worktreePath":null
        })).unwrap();
        shell.dispatch_thread_create(&create).unwrap();
        let owned = BoundAcpOwnedStore::from_event_shell_seed(shell.into_bound_seed(&thread).unwrap()).unwrap();
        let (wire, other) = duplex(4096);
        let wire = Mutex::new(Some(wire));
        let (report_eof, closed) = oneshot::channel();
        let (observe_eof, observed) = oneshot::channel();
        let (allow_eof, release) = oneshot::channel();
        let peer = tokio::spawn(async move {
            let (reader, writer) = split(other);
            let mut peer = AcpTransport::new(BufReader::new(reader), writer);
            let (id, _) = request(&mut peer, "initialize").await;
            success(&mut peer, id, json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"}})).await;
            let (id, _) = request(&mut peer, "session/new").await;
            success(&mut peer, id, json!({
                "sessionId":NATIVE_SESSION,
                "configOptions":[{"configId":"model","name":"Fixture","category":"model","type":"select",
                    "currentValue":model,"options":[{"value":model,"name":"Fixture"}]}]
            })).await;
            let (id, prompt) = request(&mut peer, "session/prompt").await;
            assert_eq!(prompt["sessionId"], NATIVE_SESSION);
            success(&mut peer, id, json!({})).await;
            update(&mut peer, json!({
                "sessionUpdate":"agent_message_chunk","messageId":"generated-provisional",
                "content":{"type":"text","text":PREFIX}
            })).await;
            let Some(Frame::Notification {method, params}) = peer.read_frame().await.unwrap() else {
                panic!("expected the exact prompt cancel");
            };
            assert_eq!(method, "session/cancel");
            assert_eq!(params, Some(json!({"sessionId":NATIVE_SESSION})));
            update(&mut peer, json!({"sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"})).await;
            assert!(peer.read_frame().await.unwrap().is_none());
            observe_eof.send(()).unwrap();
            release.await.unwrap();
            report_eof.send(()).unwrap();
        });
        let adapter = AcpProviderAdapter::with_bound_transport(
            instance.clone(), model, ProtocolGeneration::V2, owned.cwd(), move || {
                wire.lock().unwrap().take().ok_or_else(|| AdapterError::new(
                    "FixtureTransportUsed", "The fixture is one-shot.",
                ))
            },
        ).unwrap();
        let session = ProviderSessionId::new(Uuid::new_v4().to_string());
        let live = adapter.open_session(OpenSessionInput {
            thread_id:thread.clone(), provider_session_id:session.clone(),
            model_selection:model_selection.clone(), runtime_policy:Map::new(), rest:Map::new(),
        }).await.unwrap();
        let idle = live.ensure_thread(EnsureThreadInput {
            thread_id:thread.clone(), model_selection:model_selection.clone(),
            runtime_policy:Map::new(), rest:Map::new(),
        }).await.unwrap();
        let binding = BoundAcpStart::capture(
            &project,&thread,&session,&instance,owned.cwd(),live.provider_session(),&idle,
        ).unwrap();
        let (owner, task) = new_original_dispatch_stopped_event_shell_owner(
            owned,binding,adapter,live,closed,(send_id.clone(),stop_id.clone(),model_selection),
        ).unwrap();
        let mut task = spawn_local(task);
        let send = ServerCommand::decode_client(&json!({
            "type":"message.dispatch","commandId":send_id.as_str(),"threadId":thread.as_str(),
            "messageId":Uuid::new_v4().to_string(),"createdBy":"user","creationSource":"web",
            "text":PROMPT,"attachments":[],"dispatchMode":{"type":"start_immediately"}
        })).unwrap();
        let send_seq = owner.dispatch_original_message(send).await.unwrap();
        loop {
            if matches!(owner.status(&send_id).await.unwrap(),
                super::bound_acp_route_status::BoundAcpRouteStatus::Running { prefix: Some(prefix) } if prefix == PREFIX)
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        let stop = ServerCommand::decode_client(&json!({
            "type":"thread.stop","commandId":stop_id.as_str(),"threadId":thread.as_str()
        })).unwrap();
        let stop_seq = owner.stop_original_thread(stop).await.unwrap();
        assert!(stop_seq > send_seq);
        loop {
            if matches!(owner.history(&send_id).await.unwrap(), BoundAcpNativeHistory::Interrupted) {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
        drop(owner);
        observed.await.unwrap();
        assert!(timeout(Duration::from_millis(50), &mut task).await.is_err());
        allow_eof.send(()).unwrap();
        peer.await.unwrap();
        let artifact = task.await.unwrap().unwrap();
        assert_eq!(artifact.project(), &project);
        assert_eq!(artifact.thread(), &thread);
        assert_eq!(artifact.commands(), (&send_id, &stop_id));
        assert_eq!(artifact.sequences().0, stop_seq);
        assert!(artifact.sequences().1 > stop_seq);
    })).await.expect("bounded original interrupted reopen acceptance");
}
