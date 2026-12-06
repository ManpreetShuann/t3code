use rusqlite::{Transaction, params};
use serde_json::json;
use services::orch_engine::{
    ids::{RunAttemptId, RunId, ThreadId},
    run_fence_sqlite::{require_current_running_attempt, require_current_starting_attempt},
};
use services::orchestration::db::Store;
use t3_native_server::services;

const TIME: &str = "2026-12-06T19:00:00.000Z";
const CONFLICT: &str = "run finalization fence conflict";
const CORRUPT: &str = "invalid run projection for finalization fence";

fn fence(tx: &Transaction<'_>, thread: &str, run: &str, attempt: &str) -> Result<(), String> {
    require_current_running_attempt(
        tx,
        &ThreadId::new(thread),
        &RunId::new(run),
        &RunAttemptId::new(attempt),
    )
    .map_err(|error| error.0)
}

fn run_payload(status: &str, attempt: &str) -> String {
    json!({
        "id":"run-1","threadId":"thread-1","status":status,"activeAttemptId":attempt
    })
    .to_string()
}

fn seed(tx: &Transaction<'_>, status: &str, payload: &str) {
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
            (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)
         VALUES ('run-1', 'thread-1', 1, 'fixture-acp', ?1, ?2, ?3)",
        params![status, TIME, payload],
    )
    .unwrap();
}

#[test]
fn only_matches_the_exact_current_running_attempt_in_the_caller_transaction() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    assert_eq!(
        fence(&tx, "thread-1", "run-1", "attempt-1"),
        Err(CONFLICT.into())
    );
    seed(&tx, "running", &run_payload("running", "attempt-1"));
    assert_eq!(fence(&tx, "thread-1", "run-1", "attempt-1"), Ok(()));
    for (thread, run, attempt) in [
        ("thread-2", "run-1", "attempt-1"),
        ("thread-1", "run-2", "attempt-1"),
        ("thread-1", "run-1", "attempt-2"),
    ] {
        assert_eq!(fence(&tx, thread, run, attempt), Err(CONFLICT.into()));
    }
    tx.execute(
        "UPDATE orchestration_v2_projection_runs SET payload_json = ?1",
        [run_payload("running", "attempt-2")],
    )
    .unwrap();
    assert_eq!(
        fence(&tx, "thread-1", "run-1", "attempt-1"),
        Err(CONFLICT.into())
    );
    assert_eq!(fence(&tx, "thread-1", "run-1", "attempt-2"), Ok(()));
    tx.rollback().unwrap();
    let count: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_runs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn terminal_status_is_stale_and_bad_projections_fail_closed() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    seed(&tx, "interrupted", &run_payload("interrupted", "attempt-1"));
    assert_eq!(
        fence(&tx, "thread-1", "run-1", "attempt-1"),
        Err(CONFLICT.into())
    );
    tx.execute(
        "UPDATE orchestration_v2_projection_runs SET status = 'running'",
        [],
    )
    .unwrap();
    let cases = [
        "not JSON".to_owned(),
        run_payload("completed", "attempt-1"),
        r#"{"id":"run-1","threadId":"thread-2","status":"running","activeAttemptId":"attempt-1"}"#.to_owned(),
        r#"{"id":"run-2","threadId":"thread-1","status":"running","activeAttemptId":"attempt-1"}"#.to_owned(),
        r#"{"id":"run-1","threadId":"thread-1","status":"running","activeAttemptId":1}"#.to_owned(),
        r#"{"id":"run-1","threadId":"thread-1","status":"running","activeAttemptId":"attempt-1","activeAttemptId":"attempt-2"}"#.to_owned(),
        run_payload("running", " attempt-1"),
        format!(
            "{{\"id\":\"run-1\",\"threadId\":\"thread-1\",\"status\":\"running\",\"activeAttemptId\":\"attempt-1\",\"body\":\"{}\"}}",
            "x".repeat(512 * 1024)
        ),
    ];
    for raw in cases {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json = ?1",
            [raw],
        )
        .unwrap();
        assert_eq!(
            fence(&tx, "thread-1", "run-1", "attempt-1"),
            Err(CORRUPT.into())
        );
    }
    tx.execute(
        "UPDATE orchestration_v2_projection_runs SET payload_json = CAST(?1 AS BLOB)",
        [run_payload("running", "attempt-1")],
    )
    .unwrap();
    assert_eq!(
        fence(&tx, "thread-1", "run-1", "attempt-1"),
        Err(CORRUPT.into())
    );
}

#[test]
fn ordinary_finalization_does_not_treat_a_pending_stop_signal_as_settlement() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    seed(&tx, "running", &run_payload("running", "attempt-1"));
    tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
             (turn_item_id, thread_id, run_id, node_id, ordinal, type, status, updated_at, payload_json)
         VALUES ('turn-item:run:run-1:signal:interrupt-request','thread-1','run-1','root-1',
                 1,'run_interrupt_request','completed',?1,'{}')",
        [TIME],
    )
    .unwrap();
    assert_eq!(fence(&tx, "thread-1", "run-1", "attempt-1"), Ok(()));
}

fn startup_fence(
    tx: &Transaction<'_>,
    thread: &str,
    run: &str,
    attempt: &str,
) -> Result<(), String> {
    require_current_starting_attempt(
        tx,
        &ThreadId::new(thread),
        &RunId::new(run),
        &RunAttemptId::new(attempt),
    )
    .map_err(|error| error.0)
}

#[test]
fn startup_accepts_only_the_exact_starting_run_attempt() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    let stale = || Err("run startup fence conflict".to_owned());
    assert_eq!(
        startup_fence(&tx, "thread-1", "run-1", "attempt-1"),
        stale()
    );
    seed(&tx, "starting", &run_payload("starting", "attempt-1"));
    assert_eq!(startup_fence(&tx, "thread-1", "run-1", "attempt-1"), Ok(()));
    assert_eq!(
        fence(&tx, "thread-1", "run-1", "attempt-1"),
        Err(CONFLICT.into())
    );
    for (thread, run, attempt) in [
        ("other-thread", "run-1", "attempt-1"),
        ("thread-1", "other-run", "attempt-1"),
        ("thread-1", "run-1", "other-attempt"),
    ] {
        assert_eq!(startup_fence(&tx, thread, run, attempt), stale());
    }
    for status in ["preparing", "running", "completed", "failed", "interrupted"] {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET status=?1,payload_json=?2",
            params![status, run_payload(status, "attempt-1")],
        )
        .unwrap();
        assert_eq!(
            startup_fence(&tx, "thread-1", "run-1", "attempt-1"),
            stale(),
            "{status}"
        );
        if status == "running" {
            assert_eq!(fence(&tx, "thread-1", "run-1", "attempt-1"), Ok(()));
        }
    }
}

#[test]
fn startup_refuses_denormalized_status_disagreement_in_both_directions() {
    let store = Store::open_memory().unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    seed(&tx, "starting", &run_payload("running", "attempt-1"));
    let corrupt = || Err("invalid run projection for startup fence".to_owned());
    assert_eq!(
        startup_fence(&tx, "thread-1", "run-1", "attempt-1"),
        corrupt()
    );
    tx.execute(
        "UPDATE orchestration_v2_projection_runs SET status='running',payload_json=?1",
        [run_payload("starting", "attempt-1")],
    )
    .unwrap();
    assert_eq!(
        startup_fence(&tx, "thread-1", "run-1", "attempt-1"),
        corrupt()
    );
}
