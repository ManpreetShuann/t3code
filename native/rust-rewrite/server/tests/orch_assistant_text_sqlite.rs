use rusqlite::{Transaction, params};
use serde_json::json;
use services::orch_engine::{
    assistant_text_sqlite::persist_plain_assistant_text,
    event::DomainEvent,
    ids::{
        EventId, NodeId, ProviderInstanceId, ProviderThreadId, ProviderTurnId, RawEventId,
        RunAttemptId, RunId, ThreadId, Timestamp,
    },
    ingest::{TextBinding, normalize_assistant_text},
    provider::AdapterEvent,
};
use services::orchestration::{db::Store, events::EventStore};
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

fn frame(seq: u64, text: &str, streaming: bool, at: &str) -> DomainEvent {
    let adapter_event = AdapterEvent::decode(&json!({
        "type":"message.updated","driver":"acp","message":{
            "id":"reply-1","threadId":"thread-1","runId":"run-1","nodeId":"node-1",
            "role":"assistant","text":text,"streaming":streaming,"attachments":[],
            "createdAt":MIDDLE,"updatedAt":at
        }
    }))
    .unwrap();
    with_binding(|root| {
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
    .unwrap()
}

fn seed_running(db: &Store) {
    let tx = db.connection().unchecked_transaction().unwrap();
    seed(&tx);
    tx.commit().unwrap();
}

fn stored(db: &Store, sql: &str) -> i64 {
    db.connection()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

#[test]
fn assistant_facts_persist_and_project_without_command_attribution() {
    let db = Store::open_memory().unwrap();
    seed_running(&db);
    let frames = [
        frame(1, "partial", true, MIDDLE),
        frame(2, "final", false, END),
    ];
    let persisted = with_binding(|binding| {
        persist_plain_assistant_text(&db, binding, &RunAttemptId::new("attempt-1"), &frames)
    })
    .unwrap();
    assert_eq!(persisted.len(), 2);
    assert!(persisted[0].sequence < persisted[1].sequence);
    assert!(persisted.iter().all(|row| row.command_id.is_none()));
    assert_eq!(
        stored(
            &db,
            "SELECT COUNT(*) FROM orchestration_events
             WHERE stream_id='thread-1' AND actor_kind='provider' AND command_id IS NULL"
        ),
        2
    );
    assert_eq!(
        stored(
            &db,
            "SELECT COUNT(*) FROM orchestration_v2_projection_messages
             WHERE message_id='reply-1' AND streaming=0 AND json_extract(payload_json,'$.text')='final'"
        ),
        1
    );
}

#[test]
fn projection_conflict_rolls_back_both_events_and_partial_reply() {
    let db = Store::open_memory().unwrap();
    seed_running(&db);
    let mut frames = [
        frame(1, "partial", true, MIDDLE),
        frame(2, "final", false, END),
    ];
    // Both input facts are well formed, but the second cannot change the
    // first projected message's creation time.
    frames[1].payload["createdAt"] = json!(END);
    let error = with_binding(|binding| {
        persist_plain_assistant_text(&db, binding, &RunAttemptId::new("attempt-1"), &frames)
    })
    .unwrap_err();
    assert_eq!(error.0, "plain assistant message projection conflict");
    assert_eq!(
        EventStore::new(&db)
            .latest_agent_sequence(Some("thread-1"))
            .unwrap(),
        0
    );
    assert_eq!(
        stored(
            &db,
            "SELECT COUNT(*) FROM orchestration_v2_projection_messages"
        ),
        0
    );
}

#[test]
fn stale_attempt_cannot_append() {
    let db = Store::open_memory().unwrap();
    seed_running(&db);
    let event = frame(1, "final", false, MIDDLE);
    let error = with_binding(|binding| {
        persist_plain_assistant_text(&db, binding, &RunAttemptId::new("displaced"), &[event])
    })
    .unwrap_err();
    assert_eq!(error.0, "run finalization fence conflict");
    assert_eq!(stored(&db, "SELECT COUNT(*) FROM orchestration_events"), 0);
}
