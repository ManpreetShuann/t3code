//! Connect an actual scoped ACP handshake to the insert-only SQLite handoff.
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
            bound_acp_session_sqlite::register_bound_acp_ready_session,
            bound_acp_start::BoundAcpStart,
            ids::{ProjectId, ProviderInstanceId, ProviderSessionId, ThreadId},
            provider::{AdapterError, EnsureThreadInput, OpenSessionInput, ProviderAdapter},
        },
        orchestration::db::Store,
    },
};
use tokio::io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split};
use tokio::{sync::oneshot, time::timeout};

const PROJECT: &str = "bound-acp-test-project";
const THREAD: &str = "bound-acp-test-thread";
const INSTANCE: &str = "bound-acp-test-instance";
const APP_SESSION: &str = "bound-acp-app-session";
const PEER_SESSION: &str = "peer-selected-session-not-app-id";
const MODEL: &str = "fixture-model";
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
                   "archivedAt":null,"deletedAt":null,"activeProviderThreadId":null})
            .to_string(),
        ],
    )
    .unwrap();
}

#[tokio::test]
async fn bound_handshake_stages_only_its_exact_pristine_project_session() {
    timeout(Duration::from_secs(8), async {
        let scratch = private_directory();
        let cwd = scratch.path().canonicalize().unwrap();
        let wrong = private_directory();
        let wrong_cwd = wrong.path().canonicalize().unwrap();
        let db_dir = private_directory();
        let store = Store::open(db_dir.path()).unwrap();
        seed(&store, &cwd);

        let (port, peer) = duplex(4096);
        let port = Mutex::new(Some(port));
        let wanted_cwd = cwd.to_str().unwrap().to_owned();
        let (finish, finished) = oneshot::channel::<()>();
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
                result: json!({"sessionId": PEER_SESSION}),
            })
            .await
            .unwrap();
            finished.await.unwrap();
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
                model_selection,
                runtime_policy: Map::new(),
                rest: Map::new(),
            })
            .await
            .unwrap();

        let capture = |project: &ProjectId, thread: &ThreadId, cwd: &Path, idle: &Value| {
            BoundAcpStart::capture(project, thread, &app_session, &instance, cwd, ready, idle)
        };
        assert!(capture(&project, &ThreadId::new("foreign-thread"), &cwd, &idle).is_err());
        assert!(capture(&project, &thread, &wrong_cwd, &idle).is_err());
        let mut invalid_native = idle.clone();
        invalid_native["nativeThreadRef"]["nativeId"] = json!("invalid\npeer");
        assert!(capture(&project, &thread, &cwd, &invalid_native).is_err());

        let foreign = capture(&ProjectId::new("foreign-project"), &thread, &cwd, &idle).unwrap();
        assert!(register_bound_acp_ready_session(&store, &foreign).is_err());
        let start = capture(&project, &thread, &cwd, &idle).unwrap();
        assert_eq!(start.native_session(), PEER_SESSION);
        assert_eq!(
            start.provider_thread().as_str(),
            format!("wire-acp:{APP_SESSION}")
        );
        assert_ne!(start.native_session(), start.session().as_str());
        assert_eq!(start.idle(), &idle);

        assert!(register_bound_acp_ready_session(&store, &start).unwrap());
        assert!(!register_bound_acp_ready_session(&store, &start).unwrap());
        drop(store);
        let store = Store::open(db_dir.path()).unwrap();
        let row: (String, String, String, String, String, String) = store.connection().query_row(
            "SELECT t.project_id,s.thread_id,s.provider_instance_id,s.driver,s.status,s.payload_json
             FROM orchestration_v2_projection_provider_sessions AS s
             JOIN orchestration_v2_projection_threads AS t ON t.thread_id=s.thread_id
             WHERE s.provider_session_id=?1",
            [APP_SESSION],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
        ).unwrap();
        assert_eq!(row.0, PROJECT);
        assert_eq!(row.1, THREAD);
        assert_eq!(row.2, INSTANCE);
        assert_eq!(row.3, "acp");
        assert_eq!(row.4, "ready");
        assert_eq!(serde_json::from_str::<Value>(&row.5).unwrap(), *ready);
        assert!(!register_bound_acp_ready_session(&store, &start).unwrap());

        // Ready staging does not attach or persist a provider thread. The
        // correlated peer-selected ID stays in the checked handoff above.
        for table in [
            "orchestration_v2_projection_provider_threads",
            "orchestration_v2_projection_provider_session_bindings",
            "orchestration_v2_effect_outbox",
        ] {
            let count: u64 = store
                .connection()
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "unexpected side effect: {table}");
        }
        drop(session);
        finish.send(()).unwrap();
        peer.await.unwrap();
    })
    .await
    .expect("the in-memory ACP fixture must complete within its deadline");
}
