use rusqlite::{Transaction, params};
use serde_json::{Value, json};
use services::orch_engine::{
    event::StoredEvent,
    ids::{
        EventId, NodeId, ProviderInstanceId, ProviderThreadId, ProviderTurnId, RawEventId, RunId,
        ThreadId, Timestamp,
    },
    ingest::{TextBinding, normalize_assistant_text},
    project_text_sqlite::project_plain_assistant_messages,
    provider::AdapterEvent,
};
use services::orchestration::db::Store;
use t3_native_server::services;

const START: &str = "2026-12-06T19:00:00.000Z";
const MIDDLE: &str = "2026-12-06T19:00:01.000Z";
const END: &str = "2026-12-06T19:00:02.000Z";

fn with_binding<T>(use_binding: impl FnOnce(&TextBinding<'_>) -> T) -> T {
    use_binding(&TextBinding {
        thread: &ThreadId::new("thread-1"),
        run: &RunId::new("run-1"),
        node: &NodeId::new("node-1"),
        instance: &ProviderInstanceId::new("instance-acp"),
        driver: "acp",
        provider_thread: Some(&ProviderThreadId::new("provider-thread-1")),
        provider_turn: Some(&ProviderTurnId::new("provider-turn-1")),
    })
}

fn seed(tx: &Transaction<'_>) {
    tx.execute(
        "INSERT INTO orchestration_v2_projection_threads
          (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
           active_provider_thread_id,created_at,updated_at,payload_json,provider_instance_id)
         VALUES ('thread-1','project-1','Keep title','instance-acp','approval-required','default',
                 'provider-thread-1',?1,?1,?2,'instance-acp')",
        params![START,json!({
            "id":"thread-1","activeProviderThreadId":"provider-thread-1","providerInstanceId":"instance-acp",
            "archivedAt":null,"deletedAt":null,"updatedAt":START,"title":"Keep title"
        }).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
          (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
         VALUES ('run-1','thread-1',1,'instance-acp','instance-acp','provider-thread-1','running',?1,?2)",
        params![START,json!({
            "id":"run-1","threadId":"thread-1","rootNodeId":"node-1",
            "providerInstanceId":"instance-acp","status":"running","activeAttemptId":"attempt-1"
        }).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
          (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,provider_turn_id,started_at,payload_json)
         VALUES ('node-1','thread-1','run-1','node-1','root_turn','running','provider-thread-1',NULL,?1,?2)",
        params![START, json!({"providerTurnId":null}).to_string()],
    ).unwrap();
    tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_turns
          (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,ordinal,status,started_at,payload_json)
         VALUES ('provider-turn-1','thread-1','provider-thread-1','node-1','attempt-1',1,'running',?1,?2)",
        params![START,json!({
            "id":"provider-turn-1","providerThreadId":"provider-thread-1","nodeId":"node-1",
            "runAttemptId":"attempt-1","status":"running","completedAt":null
        }).to_string()],
    ).unwrap();
}

fn frame(seq: u64, text: &str, streaming: bool, at: &str) -> StoredEvent {
    let adapter_event = AdapterEvent::decode(&json!({
        "type":"message.updated","driver":"acp","message":{
            "id":"reply-1","threadId":"thread-1","runId":"run-1","nodeId":"node-1",
            "role":"assistant","text":text,"streaming":streaming,"attachments":[],
            "createdAt":MIDDLE,"updatedAt":at
        }
    }))
    .unwrap();
    let event = with_binding(|root| {
        normalize_assistant_text(
            TextBinding {
                thread: root.thread,
                run: root.run,
                node: root.node,
                driver: root.driver,
                instance: root.instance,
                provider_thread: root.provider_thread,
                provider_turn: root.provider_turn,
            },
            root.instance,
            &adapter_event,
            EventId::new(format!("event-{seq}")),
            Some(RawEventId::new(format!("raw-{seq}"))),
            Timestamp::new(at),
        )
    })
    .unwrap();
    StoredEvent {
        sequence: seq,
        command_id: None,
        event,
    }
}

fn project(tx: &Transaction<'_>, frames: &[StoredEvent]) -> Result<(), String> {
    with_binding(|binding| project_plain_assistant_messages(tx, binding, frames))
        .map_err(|err| err.0)
}

fn fts(tx: &Transaction<'_>, term: &str) -> i64 {
    tx.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_message_search WHERE orchestration_v2_message_search MATCH ?1",
        [term],
        |row| row.get(0),
    ).unwrap()
}

#[test]
fn same_millisecond_stream_crystallizes_to_one_indexed_original_message() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    project(
        &tx,
        &[
            frame(1, "Partialfirst", true, MIDDLE),
            frame(2, "Partialsecond", true, MIDDLE),
        ],
    )
    .unwrap();
    assert_eq!(fts(&tx, "Partialsecond"), 0);
    let completed = frame(3, "Finalanswer with an apostrophe’s shape", false, END);
    project(&tx, std::slice::from_ref(&completed)).unwrap();
    project(&tx, std::slice::from_ref(&completed)).unwrap();
    assert_eq!(fts(&tx, "Finalanswer"), 1);
    assert_eq!(fts(&tx, "Partialsecond"), 0);
    let result: (String,String,String,String,i64,String,String,String,Option<String>) = tx.query_row(
        "SELECT message_id,thread_id,run_id,node_id,streaming,created_at,updated_at,payload_json,search_text
         FROM orchestration_v2_projection_messages",
        [],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?)),
    ).unwrap();
    assert_eq!(
        (&result.0[..], &result.1[..], &result.2[..], &result.3[..]),
        ("reply-1", "thread-1", "run-1", "node-1")
    );
    assert_eq!(
        (result.4, result.5.as_str(), result.6.as_str()),
        (0, MIDDLE, END)
    );
    assert_eq!(
        serde_json::from_str::<Value>(&result.7).unwrap(),
        completed.event.payload
    );
    assert!(result.8.is_none());
    let app: (String,String,String) = tx.query_row(
        "SELECT title, active_provider_thread_id, updated_at FROM orchestration_v2_projection_threads",
        [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).unwrap();
    assert_eq!(
        app,
        ("Keep title".into(), "provider-thread-1".into(), END.into())
    );
    assert!(project(&tx, &[frame(4, "Cannot revise final answer", false, END)]).is_err());
    assert_eq!(fts(&tx, "Finalanswer"), 1);
}

#[test]
fn refuses_foreign_or_user_message_id_collision_without_replacing_record() {
    for (thread, role) in [("other", "assistant"), ("thread-1", "user")] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx);
        let old = json!({"id":"reply-1","text":"Safeoriginal"}).to_string();
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages
               (message_id,thread_id,run_id,node_id,role,streaming,created_at,updated_at,payload_json)
             VALUES ('reply-1',?1,'run-1','node-1',?2,1,?3,?3,?4)",
            params![thread,role,MIDDLE,old],
        ).unwrap();
        assert!(project(&tx, &[frame(1, "Must not replace", false, END)]).is_err());
        let unchanged: String = tx.query_row(
            "SELECT payload_json FROM orchestration_v2_projection_messages WHERE message_id='reply-1'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(unchanged, old);
    }
}

#[test]
fn refuses_stale_owners_unordered_frames_attachments_and_search_rewrites() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    let plain = frame(2, "Ordinary", false, END);
    let mut toolish = plain.clone();
    toolish.event.payload["attachments"] = json!([{"id":"attachment"}]);
    assert!(project(&tx, &[toolish]).is_err());
    assert!(project(&tx, &[frame(3, "[label](https://bad.invalid)", false, END)]).is_err());
    assert!(project(&tx, &[plain.clone(), frame(1, "Outdated", true, MIDDLE)]).is_err());
    tx.execute(
        "UPDATE orchestration_v2_projection_nodes SET kind='tool'",
        [],
    )
    .unwrap();
    assert!(project(&tx, &[plain]).is_err());
    let count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_messages",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn participates_in_caller_rollback_including_fts_and_thread_touch() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    tx.commit().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    project(&tx, &[frame(1, "Temporaryreply", false, END)]).unwrap();
    assert_eq!(fts(&tx, "Temporaryreply"), 1);
    tx.rollback().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    assert_eq!(fts(&tx, "Temporaryreply"), 0);
    let updated: String = tx
        .query_row(
            "SELECT updated_at FROM orchestration_v2_projection_threads WHERE thread_id='thread-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(updated, START);
}

#[test]
fn bound_turn_must_own_current_attempt_even_when_node_backref_is_null() {
    for corrupt in [
        "UPDATE orchestration_v2_projection_provider_turns SET run_attempt_id='old-attempt',
          payload_json=json_set(payload_json,'$.runAttemptId','old-attempt')",
        "UPDATE orchestration_v2_projection_provider_turns SET thread_id='other-thread'",
        "UPDATE orchestration_v2_projection_provider_turns SET provider_thread_id='other-provider-thread'",
        "UPDATE orchestration_v2_projection_provider_turns SET node_id='other-node'",
        "UPDATE orchestration_v2_projection_provider_turns SET status='completed'",
        "DELETE FROM orchestration_v2_projection_provider_turns",
        "UPDATE orchestration_v2_projection_nodes SET provider_turn_id='foreign-turn',
          payload_json=json_set(payload_json,'$.providerTurnId','foreign-turn')",
        "UPDATE orchestration_v2_projection_nodes SET payload_json='{}'",
        "UPDATE orchestration_v2_projection_nodes SET
          payload_json=json_set(payload_json,'$.providerTurnId','provider-turn-1')",
    ] {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        seed(&tx);
        tx.execute(corrupt, []).unwrap();
        assert!(
            project(&tx, &[frame(1, "Not admitted", false, END)]).is_err(),
            "{corrupt}"
        );
        assert_eq!(fts(&tx, "admitted"), 0);
    }
}

#[test]
fn bound_turn_allows_same_node_backref_when_index_and_payload_agree() {
    let db = Store::open_memory().unwrap();
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    tx.execute(
        "UPDATE orchestration_v2_projection_nodes SET provider_turn_id='provider-turn-1',
        payload_json=json_set(payload_json,'$.providerTurnId','provider-turn-1')",
        [],
    )
    .unwrap();
    project(&tx, &[frame(1, "Allowedtext", false, END)]).unwrap();
    assert_eq!(fts(&tx, "Allowedtext"), 1);
}
