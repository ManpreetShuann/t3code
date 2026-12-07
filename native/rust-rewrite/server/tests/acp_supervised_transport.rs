//! Exercise native ACP over a disposable, fixed local stdio fixture.
//! There is no provider executable, external service, or inherited account.

#![cfg(target_os = "linux")]

use std::{
    fs::Permissions, os::unix::fs::PermissionsExt, path::Path, process::Stdio, sync::Mutex,
    time::Duration,
};

use serde_json::{Map, Value, json};
use t3_native_server::{
    acp_owned_stdio::OwnedAcpStdio,
    acp_provider_adapter::AcpProviderAdapter,
    acp_transport::ProtocolGeneration,
    services::orch_engine::{
        ids::{
            NodeId, ProviderInstanceId, ProviderSessionId, ProviderTurnId, RunAttemptId, RunId,
            ThreadId,
        },
        provider::{
            AdapterError, AdapterEvent, EnsureThreadInput, InterruptInput, OpenSessionInput,
            ProviderAdapter, TurnInput,
        },
    },
};
use tokio::{
    process::Command,
    sync::broadcast,
    time::{sleep, timeout},
};

const SESSION: &str = "owned-stdio-fixture";
const MODEL: &str = "fixture-model";
const FIRST: &str = "A fixed synthetic prompt";
const SECOND: &str = "Wait for the fixed synthetic Stop";

const PEER: &str = r#"
import json
import os
import sys

session = "owned-stdio-fixture"

def read(method):
    frame = json.loads(sys.stdin.readline())
    assert frame["jsonrpc"] == "2.0" and frame["method"] == method
    return frame

def write(**frame):
    print(json.dumps({"jsonrpc": "2.0", **frame}), flush=True)

def update(**body):
    write(method="session/update", params={"sessionId": session, "update": body})

init = read("initialize")
assert init["params"]["protocolVersion"] == 2
write(id=init["id"], result={"protocolVersion": 2, "info": {"name": "fixed-fixture", "version": "1"}})
start = read("session/new")
assert start["params"] == {"cwd": os.getcwd(), "mcpServers": []}
assert all(name not in os.environ for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GITHUB_TOKEN"))
write(id=start["id"], result={"sessionId": session})
for i, text in enumerate(("A fixed synthetic prompt", "Wait for the fixed synthetic Stop"), 1):
    prompt = read("session/prompt")
    assert prompt["params"] == {"sessionId": session, "prompt": [{"type": "text", "text": text}]}
    write(id=prompt["id"], result={})
    if i == 1:
        for part in ("Fixed ", "child reply"):
            update(sessionUpdate="agent_message_chunk", messageId="fixed-message", content={"type": "text", "text": part})
        update(sessionUpdate="state_update", state="idle", stopReason="end_turn")
    else:
        stop = read("session/cancel")
        assert "id" not in stop and stop["params"] == {"sessionId": session}
        update(sessionUpdate="state_update", state="idle", stopReason="cancelled")

# Keep the child alive after the turn so dropping the native owner, rather
# than a script that already exited, must close and reap the transport.
assert not sys.stdin.read()
"#;

fn turn(
    thread: &ThreadId,
    instance: &ProviderInstanceId,
    record: &Value,
    ordinal: i64,
    text: &str,
) -> TurnInput {
    let mut provider_thread = record.clone();
    provider_thread["status"] = json!("active");
    provider_thread["firstRunOrdinal"] = json!(1);
    provider_thread["lastRunOrdinal"] = json!(ordinal);
    TurnInput {
        thread_id: thread.clone(),
        run_id: RunId::new(format!("stdio-fixture-run-{ordinal}")),
        run_ordinal: ordinal,
        provider_turn_ordinal: ordinal,
        attempt_id: RunAttemptId::new(format!("stdio-fixture-attempt-{ordinal}")),
        root_node_id: NodeId::new(format!("stdio-fixture-root-{ordinal}")),
        app_thread: json!({"id":thread,"providerInstanceId":instance,"activeProviderThreadId":record["id"]}),
        provider_thread,
        message: json!({"messageId":format!("stdio-fixture-message-{ordinal}"),"text":text,"attachments":[],"createdBy":"user","creationSource":"web"}),
        model_selection: Map::from_iter([
            ("instanceId".into(), json!(instance)),
            ("model".into(), json!(MODEL)),
        ]),
        runtime_policy: Map::new(),
        rest: Map::new(),
    }
}

async fn event(stream: &mut broadcast::Receiver<AdapterEvent>, kind: &str) -> Value {
    let item = stream.recv().await.unwrap();
    assert_eq!(item.kind.as_str(), kind);
    Value::Object(item.body)
}

#[tokio::test]
async fn supervised_stdio_drives_scoped_native_completion_and_stop_and_reaps_the_child() {
    timeout(Duration::from_secs(12), async {
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let mut command = Command::new("/usr/bin/python3");
        let child = command
            .args(["-I", "-S", "-u", "-c", PEER])
            .env_clear()
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let proc_path = Path::new("/proc").join(pid.to_string());
        let transport = Mutex::new(Some(OwnedAcpStdio::from_child(child).unwrap()));
        let thread = ThreadId::new("stdio-fixture-thread");
        let instance = ProviderInstanceId::new("stdio-fixture-instance");
        let adapter = AcpProviderAdapter::with_bound_transport(
            instance.clone(),
            MODEL,
            ProtocolGeneration::V2,
            &cwd,
            move || {
                transport.lock().unwrap().take().ok_or_else(|| {
                    AdapterError::new("FixtureTransportUsed", "The fixture stream is one-shot.")
                })
            },
        )
        .unwrap();
        let selection = Map::from_iter([
            ("instanceId".into(), json!(instance)),
            ("model".into(), json!(MODEL)),
        ]);
        let session = adapter
            .open_session(OpenSessionInput {
                thread_id: thread.clone(),
                provider_session_id: ProviderSessionId::new("stdio-app-session"),
                model_selection: selection.clone(),
                runtime_policy: Map::new(),
                rest: Map::new(),
            })
            .await
            .unwrap();
        let record = session
            .ensure_thread(EnsureThreadInput {
                thread_id: thread.clone(),
                model_selection: selection,
                runtime_policy: Map::new(),
                rest: Map::new(),
            })
            .await
            .unwrap();
        assert_eq!(record["nativeThreadRef"]["nativeId"], SESSION);
        assert!(!session.can_resume_after_restart());
        let mut stream = session.subscribe();

        session
            .start_turn(turn(&thread, &instance, &record, 1, FIRST))
            .await
            .unwrap();
        let running = event(&mut stream, "provider_turn.updated").await;
        assert_eq!(running["providerTurn"]["status"], "running");
        let reply = event(&mut stream, "message.updated").await;
        assert_eq!(reply["message"]["text"], "Fixed child reply");
        assert_eq!(reply["message"]["threadId"], thread.as_str());
        assert_eq!(reply["message"]["streaming"], false);
        let completed = event(&mut stream, "provider_turn.updated").await;
        assert_eq!(completed["providerTurn"]["status"], "completed");
        assert_eq!(
            completed["providerTurn"]["id"],
            running["providerTurn"]["id"]
        );
        let terminal = event(&mut stream, "turn.terminal").await;
        assert_eq!(terminal["providerTurnId"], running["providerTurn"]["id"]);
        assert_eq!(terminal["status"], "completed");

        let second = turn(&thread, &instance, &record, 2, SECOND);
        let stopping = second.provider_thread.clone();
        session.start_turn(second).await.unwrap();
        let running = event(&mut stream, "provider_turn.updated").await;
        assert_eq!(running["providerTurn"]["ordinal"], 2);
        assert_eq!(running["providerTurn"]["status"], "running");
        let id = running["providerTurn"]["id"].as_str().unwrap();
        session
            .interrupt_turn(InterruptInput {
                provider_thread: stopping,
                provider_turn_id: ProviderTurnId::new(id),
                rest: Map::new(),
            })
            .await
            .unwrap();
        let stopped = event(&mut stream, "provider_turn.updated").await;
        assert_eq!(stopped["providerTurn"]["status"], "interrupted");
        let terminal = event(&mut stream, "turn.terminal").await;
        assert_eq!(terminal["providerTurnId"], id);
        assert_eq!(terminal["status"], "interrupted");

        assert!(proc_path.exists());
        drop(session);
        drop(adapter);
        timeout(Duration::from_secs(3), async {
            while proc_path.exists() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the supervised direct fixture child must be reaped after owner drop");
    })
    .await
    .expect("the disposable stdio fixture must complete within the test deadline");
}
