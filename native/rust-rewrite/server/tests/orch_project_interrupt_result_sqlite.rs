use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use t3_native_server::services::{
    orch_engine::{
        event::{DomainEvent, EventBase, EventKind, StoredEvent},
        ids::Timestamp,
        project_interrupt_result_sqlite::project_interrupt_result,
        run_completion::RootCompletionScope,
    },
    orchestration::db::Store,
};

const REQUEST: &str = "turn-item:run:run:signal:interrupt-request";
const RESULT: &str = "turn-item:run:run:signal:interrupt-result";
const START: &str = "2026-12-06T19:00:00.000Z";
const REQUESTED: &str = "2026-12-06T19:00:00.200Z";
const OBSERVED: &str = "2026-12-06T19:00:00.400Z";
const END: &str = "2026-12-06T19:00:01.000Z";

fn seed(tx: &Transaction<'_>, root_turn: Option<&str>) {
    let run = json!({
        "id":"run","threadId":"thread","ordinal":7,"rootNodeId":"root","activeAttemptId":"attempt",
        "providerThreadId":"provider-thread","providerInstanceId":"acp-fixture","status":"interrupted",
        "completedAt":END
    });
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
            (run_id,thread_id,ordinal,provider,provider_thread_id,status,requested_at,completed_at,payload_json,provider_instance_id)
         VALUES ('run','thread',7,'acp-fixture','provider-thread','interrupted',?1,?2,?3,'acp-fixture')",
        params![START, END, run.to_string()],
    )
    .unwrap();
    let attempt = json!({
        "id":"attempt","runId":"run","rootNodeId":"root","attemptOrdinal":1,"providerThreadId":"provider-thread",
        "providerInstanceId":"acp-fixture","providerTurnId":null,"status":"interrupted","reason":"initial","completedAt":END
    });
    tx.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
            (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,status,payload_json,provider_instance_id)
         VALUES ('attempt','thread','run',1,'root','acp-fixture','provider-thread','interrupted',?1,'acp-fixture')",
        [attempt.to_string()],
    )
    .unwrap();
    let root = json!({
        "id":"root","threadId":"thread","runId":"run","rootNodeId":"root","providerThreadId":"provider-thread",
        "providerTurnId":root_turn,"completedAt":END,"kind":"root_turn","status":"interrupted","countsForRun":true,
        "parentNodeId":null,"runtimeRequestId":null,"checkpointScopeId":null
    });
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
            (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,provider_turn_id,started_at,completed_at,payload_json)
         VALUES ('root','thread','run','root','root_turn','interrupted','provider-thread',?1,?2,?3,?4)",
        params![root_turn, START, END, root.to_string()],
    )
    .unwrap();
    let provider = json!({
        "id":"provider-thread","appThreadId":"thread","providerInstanceId":"acp-fixture",
        "driver":"acp","status":"idle","ownerNodeId":null
    });
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
            (provider_thread_id,thread_id,provider,status,updated_at,payload_json,driver,provider_instance_id)
         VALUES ('provider-thread','thread','acp-fixture','idle',?1,?2,'acp','acp-fixture')",
        params![END, provider.to_string()],
    )
    .unwrap();
    let turn = json!({
        "id":"turn","providerThreadId":"provider-thread","nodeId":"root","runAttemptId":"attempt",
        "ordinal":1,"status":"interrupted","startedAt":START,"completedAt":OBSERVED
    });
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_turns
            (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,started_at,completed_at,payload_json)
         VALUES ('turn','thread','provider-thread','root','attempt',1,'interrupted',?1,?2,?3)",
        params![START, OBSERVED, turn.to_string()],
    )
    .unwrap();
    let request = json!({
        "id":REQUEST,"threadId":"thread","runId":"run","nodeId":"root","providerThreadId":"provider-thread",
        "providerTurnId":"turn","nativeItemRef":null,"parentItemId":null,"ordinal":2,"status":"completed",
        "title":"Interrupt requested","startedAt":REQUESTED,"completedAt":REQUESTED,"updatedAt":REQUESTED,
        "type":"run_interrupt_request","message":"Stopped by user"
    });
    tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id,thread_id,run_id,node_id,provider_thread_id,provider_turn_id,ordinal,type,status,updated_at,payload_json)
         VALUES (?1,'thread','run','root','provider-thread','turn',2,'run_interrupt_request','completed',?2,?3)",
        params![REQUEST, REQUESTED, request.to_string()],
    )
    .unwrap();
}

fn row(root_turn: Option<&str>) -> StoredEvent {
    let mut base = EventBase::server("result-event".into(), "thread".into(), Timestamp::new(END))
        .with_run("run".into())
        .with_node("root".into());
    base.provider_instance_id = Some("acp-fixture".into());
    StoredEvent {
        sequence: 8,
        command_id: None,
        event: DomainEvent::new(
            base,
            EventKind::parse("turn-item.updated").unwrap(),
            json!({
                "id":RESULT,"threadId":"thread","runId":"run","nodeId":"root",
                "providerThreadId":"provider-thread","providerTurnId":root_turn,"nativeItemRef":null,
                "parentItemId":REQUEST,"ordinal":798,"status":"interrupted","title":"Interrupted",
                "startedAt":END,"completedAt":END,"updatedAt":END,"type":"run_interrupt_result",
                "message":"Stopped by user"
            }),
        ),
    }
}

fn project(
    tx: &Transaction<'_>,
    row: &StoredEvent,
) -> Result<(), t3_native_server::services::orchestration::db::StoreError> {
    project_interrupt_result(
        tx,
        &RootCompletionScope {
            thread: &"thread".into(),
            run: &"run".into(),
            attempt: &"attempt".into(),
            root_node: &"root".into(),
            provider_thread: &"provider-thread".into(),
            provider_turn: &"turn".into(),
            checkpoint_scope: &"checkpoint-scope".into(),
            instance: &"acp-fixture".into(),
            driver: "acp",
        },
        row,
    )
}

#[test]
fn projects_only_exact_unattributed_result_and_preserves_optional_root_link() {
    for root_turn in [None, Some("turn")] {
        let store = Store::open_memory().unwrap();
        let tx = store.connection().unchecked_transaction().unwrap();
        seed(&tx, root_turn);
        let row = row(root_turn);
        project(&tx, &row).unwrap();
        assert!(project(&tx, &row).is_err());
        let indexed: (Option<String>, String, i64, String) = tx
            .query_row(
                "SELECT provider_turn_id,parent_item_id,ordinal,payload_json
             FROM orchestration_v2_projection_turn_items WHERE turn_item_id=?1",
                [RESULT],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(indexed.0.as_deref(), root_turn);
        assert_eq!(indexed.1, REQUEST);
        assert_eq!(indexed.2, 798);
        assert_eq!(
            serde_json::from_str::<Value>(&indexed.3).unwrap(),
            row.event.payload
        );
    }
}

#[test]
fn refuses_forged_result_or_inconsistent_durable_scope_without_writing_a_result() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    seed(&tx, None);
    let valid = row(None);
    for (key, value) in [
        ("ordinal", json!(799)),
        ("parentItemId", json!("foreign-request")),
        ("message", json!("forged reason")),
        ("providerTurnId", json!("turn")),
    ] {
        let mut bad = valid.clone();
        bad.event.payload[key] = value;
        assert!(project(&tx, &bad).is_err(), "{key}");
    }
    let mut attributed = valid.clone();
    attributed.command_id = Some("not-a-provider-fact".into());
    assert!(project(&tx, &attributed).is_err());

    tx.execute(
        "UPDATE orchestration_v2_projection_run_attempts
         SET payload_json=json_set(payload_json,'$.status','running')",
        [],
    )
    .unwrap();
    assert!(project(&tx, &valid).is_err());
    let count: i64 = tx.query_row(
        "SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE type='run_interrupt_result'",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(count, 0);
}
