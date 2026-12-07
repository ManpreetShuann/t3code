//! A scoped fixture worker must never take another command's effect just
//! because it is the oldest eligible item in the shared SQLite queue.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;
use t3_native_server::services::{
    orch_engine::{
        effect::{EffectRequest, EffectStatus, PendingEffect},
        ids::{CommandId, EffectId, RunId, ThreadId, Timestamp},
        outbox::{ClaimRequest, EffectRow, Outbox},
        outbox_sqlite::SqliteOutbox,
    },
    orchestration::db::{DATABASE_FILE, Store},
};

const NOW: &str = "2026-12-07T01:00:00.000Z";

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    Store::open(dir.path()).unwrap();
    dir
}

fn outbox(dir: &tempfile::TempDir) -> SqliteOutbox {
    let connection = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
    connection.busy_timeout(Duration::from_secs(5)).unwrap();
    let now = NOW.parse::<jiff::Timestamp>().unwrap();
    SqliteOutbox::with_clock(connection, move || now)
}

fn start(command: &str, thread: &str, run: &str) -> PendingEffect {
    PendingEffect {
        id: EffectId::new(format!("effect:{command}:provider-turn.start:{run}")),
        command_id: CommandId::from(command),
        thread_id: ThreadId::from(thread),
        request: EffectRequest::decode(&json!({"type":"provider-turn.start","runId":run})).unwrap(),
        available_at: None,
    }
}

fn cleanup(command: &str, thread: &str) -> PendingEffect {
    PendingEffect::deterministic(
        CommandId::from(command),
        ThreadId::from(thread),
        EffectRequest::decode(&json!({"type":"preview.cleanup"})).unwrap(),
    )
}

fn worker(id: &str) -> ClaimRequest {
    ClaimRequest {
        worker_id: id.into(),
        ..ClaimRequest::default()
    }
}

async fn exact(
    out: &SqliteOutbox,
    worker: &ClaimRequest,
    effect: &PendingEffect,
) -> Option<EffectRow> {
    out.claim_scoped_start(worker, &effect.id, &effect.command_id, &effect.thread_id)
        .await
        .unwrap()
}

async fn assert_pending(out: &SqliteOutbox, effect: &PendingEffect) {
    let row = out.get(&effect.id).await.unwrap().unwrap();
    assert_eq!(row.status, EffectStatus::Pending);
    assert_eq!(row.attempt_count, 0);
    assert_eq!(row.lease_owner, None);
}

#[tokio::test]
async fn scoped_claim_matches_all_keys_and_never_falls_back_to_an_older_effect() {
    let dir = fixture();
    let out = outbox(&dir);
    let older = start("older-command", "older-thread", "older-run")
        .at(Timestamp::new("2026-12-07T00:59:59.000Z"));
    let target = start("target-command", "target-thread", "target-run");
    let other_kind = cleanup("cleanup-command", "cleanup-thread");
    out.enqueue(&[older.clone(), target.clone(), other_kind.clone()])
        .await
        .unwrap();

    let worker = worker("scoped-worker");
    assert!(
        out.claim_scoped_start(&worker, &target.id, &older.command_id, &target.thread_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        out.claim_scoped_start(&worker, &target.id, &target.command_id, &older.thread_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        out.claim_scoped_start(
            &worker,
            &EffectId::new("missing-effect"),
            &target.command_id,
            &target.thread_id,
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(exact(&out, &worker, &other_kind).await.is_none());
    for effect in [&older, &target, &other_kind] {
        assert_pending(&out, effect).await;
    }

    let claimed = exact(&out, &worker, &target).await.unwrap();
    assert_eq!(claimed.id, target.id);
    assert_eq!(claimed.command_id, target.command_id);
    assert_eq!(claimed.thread_id, target.thread_id);
    assert_eq!(claimed.request, target.request);
    assert_eq!(claimed.status, EffectStatus::Running);
    assert_eq!(claimed.attempt_count, 1);
    assert_eq!(claimed.lease_owner.as_deref(), Some("scoped-worker"));
    assert!(exact(&out, &worker, &target).await.is_none());
    assert_eq!(out.get(&target.id).await.unwrap().unwrap(), claimed);
    for effect in [&older, &other_kind] {
        assert_pending(&out, effect).await;
    }
    assert_eq!(
        out.claim_next(&worker).await.unwrap().unwrap().id,
        older.id,
        "the unrelated item stayed pending and eligible for its own worker"
    );
}

#[tokio::test]
async fn scoped_start_respects_same_thread_queue_and_availability() {
    let dir = fixture();
    let out = outbox(&dir);
    let head = cleanup("head-command", "fixture-thread");
    let target = start("target-command", "fixture-thread", "target-run");
    let future = start("future-command", "future-thread", "future-run")
        .at(Timestamp::new("2026-12-07T01:00:01.000Z"));
    out.enqueue(&[head.clone(), target.clone(), future.clone()])
        .await
        .unwrap();

    let worker = worker("scoped-worker");
    assert!(exact(&out, &worker, &target).await.is_none());
    assert!(exact(&out, &worker, &future).await.is_none());
    assert_pending(&out, &head).await;
    assert_pending(&out, &target).await;
    assert_pending(&out, &future).await;

    assert_eq!(out.claim_next(&worker).await.unwrap().unwrap().id, head.id);
    assert!(exact(&out, &worker, &target).await.is_none());
    assert!(out.succeed(&head.id, &worker.worker_id).await.unwrap());
    assert_eq!(exact(&out, &worker, &target).await.unwrap().id, target.id);
}

#[tokio::test]
async fn simultaneous_exact_leases_from_distinct_connections_have_one_winner() {
    let dir = fixture();
    let first = outbox(&dir);
    let second = outbox(&dir);
    let target = start("target-command", "fixture-thread", "target-run");
    first.enqueue(std::slice::from_ref(&target)).await.unwrap();

    let worker_a = worker("fixture-worker-a");
    let worker_b = worker("fixture-worker-b");
    let (a, b) = tokio::join!(
        exact(&first, &worker_a, &target),
        exact(&second, &worker_b, &target),
    );
    let winner = match (a, b) {
        (Some(row), None) => {
            assert_eq!(row.lease_owner.as_deref(), Some("fixture-worker-a"));
            row
        }
        (None, Some(row)) => {
            assert_eq!(row.lease_owner.as_deref(), Some("fixture-worker-b"));
            row
        }
        _ => panic!("one connection must take the only exact lease"),
    };
    assert_eq!(winner.id, target.id);
    assert_eq!(winner.attempt_count, 1);
    assert_eq!(winner.status, EffectStatus::Running);
    assert_eq!(second.get(&target.id).await.unwrap().unwrap(), winner);
}

#[tokio::test]
async fn malformed_exact_candidate_does_not_consume_or_quarantine_any_effect() {
    let dir = fixture();
    let out = outbox(&dir);
    let unrelated = start("older-command", "another-thread", "another-run");
    let target = start("target-command", "fixture-thread", "target-run");
    out.enqueue(&[unrelated.clone(), target.clone()])
        .await
        .unwrap();
    let connection = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
    connection
        .execute(
            "UPDATE orchestration_v2_effect_outbox SET payload_json=?1 WHERE effect_id=?2",
            (
                r#"{"type":"provider-turn.start","runId":"wrong-run","runId":"target-run"}"#,
                target.id.as_str(),
            ),
        )
        .unwrap();
    let worker = worker("scoped-worker");
    assert!(
        out.claim_scoped_start(&worker, &target.id, &target.command_id, &target.thread_id)
            .await
            .is_err()
    );
    assert_pending(&out, &target).await;
    assert_pending(&out, &unrelated).await;
}

async fn fresh(
    out: &SqliteOutbox,
    worker: &ClaimRequest,
    effect: &PendingEffect,
    run: &str,
) -> Option<EffectRow> {
    out.claim_fresh_scoped_start(
        worker,
        &effect.id,
        &effect.command_id,
        &effect.thread_id,
        &RunId::from(run),
    )
    .await
    .unwrap()
}

fn persisted_start(connection: &Connection, effect: &PendingEffect) -> String {
    connection
        .query_row(
            "SELECT json_array(effect_id, command_id, thread_id, effect_type,
                               payload_json, status, attempt_count, available_at,
                               lease_owner, lease_expires_at, created_at, updated_at,
                               completed_at, last_error)
               FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
            [effect.id.as_str()],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn fresh_exact_start_has_one_generation_one_winner_without_taking_older_sibling() {
    let dir = fixture();
    let first = outbox(&dir);
    let second = outbox(&dir);
    let sibling = start("sibling-command", "sibling-thread", "sibling-run")
        .at(Timestamp::new("2026-12-07T00:59:59.000Z"));
    let target = start("target-command", "target-thread", "target-run");
    first
        .enqueue(&[sibling.clone(), target.clone()])
        .await
        .unwrap();

    let worker_a = worker("fixture-worker-a");
    let worker_b = worker("fixture-worker-b");
    let (a, b) = tokio::join!(
        fresh(&first, &worker_a, &target, "target-run"),
        fresh(&second, &worker_b, &target, "target-run"),
    );
    let (winner, owner) = match (a, b) {
        (Some(row), None) => (row, worker_a.worker_id),
        (None, Some(row)) => (row, worker_b.worker_id),
        _ => panic!("only one connection may claim generation one of the exact Start"),
    };
    assert_eq!(winner.id, target.id);
    assert_eq!(winner.command_id, target.command_id);
    assert_eq!(winner.thread_id, target.thread_id);
    assert_eq!(winner.request, target.request);
    assert_eq!(winner.status, EffectStatus::Running);
    assert_eq!(winner.attempt_count, 1);
    assert_eq!(winner.lease_owner.as_deref(), Some(owner.as_str()));
    assert_eq!(second.get(&target.id).await.unwrap().unwrap(), winner);
    assert_pending(&second, &sibling).await;
}

#[tokio::test]
async fn retried_pending_start_and_process_loss_cancellation_cannot_be_redelivered() {
    let dir = fixture();
    let before_loss = outbox(&dir);
    let retired = start("retired-command", "retired-thread", "retired-run");
    let running = start("running-command", "running-thread", "running-run");
    let unclaimed = start("unclaimed-command", "unclaimed-thread", "unclaimed-run");
    before_loss
        .enqueue(&[retired.clone(), running.clone(), unclaimed.clone()])
        .await
        .unwrap();
    let previous = worker("previous-process");
    let next = worker("next-process");
    fresh(&before_loss, &previous, &retired, "retired-run")
        .await
        .unwrap();
    fresh(&before_loss, &previous, &running, "running-run")
        .await
        .unwrap();
    assert!(
        before_loss
            .retry(&retired.id, &previous.worker_id, "outcome unknown", 0)
            .await
            .unwrap()
    );

    let reopened = outbox(&dir);
    let connection = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
    let retired_pending = reopened.get(&retired.id).await.unwrap().unwrap();
    assert_eq!(retired_pending.status, EffectStatus::Pending);
    assert_eq!(retired_pending.attempt_count, 1);
    let raw_before = persisted_start(&connection, &retired);
    assert!(
        fresh(&reopened, &next, &retired, "retired-run")
            .await
            .is_none()
    );
    assert_eq!(persisted_start(&connection, &retired), raw_before);
    assert_pending(&reopened, &unclaimed).await;

    let reconciliation = reopened.reconcile_after_process_loss().await.unwrap();
    assert_eq!((reconciliation.requeued, reconciliation.cancelled), (0, 3));
    for (effect, run, generation) in [
        (&retired, "retired-run", 1),
        (&running, "running-run", 1),
        (&unclaimed, "unclaimed-run", 0),
    ] {
        let row = reopened.get(&effect.id).await.unwrap().unwrap();
        assert_eq!(row.status, EffectStatus::Cancelled);
        assert_eq!(row.attempt_count, generation);
        let raw_before = persisted_start(&connection, effect);
        assert!(fresh(&reopened, &next, effect, run).await.is_none());
        assert_eq!(persisted_start(&connection, effect), raw_before);
    }
}

#[tokio::test]
async fn fresh_exact_start_rolls_back_wrong_or_duplicate_run_payloads() {
    let dir = fixture();
    let out = outbox(&dir);
    let worker = worker("fixture-worker");
    let sibling = start("sibling-command", "sibling-thread", "sibling-run");
    let target = start("target-command", "target-thread", "target-run");
    out.enqueue(&[sibling.clone(), target.clone()])
        .await
        .unwrap();
    let connection = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
    let clean = persisted_start(&connection, &target);
    assert!(
        out.claim_fresh_scoped_start(
            &worker,
            &target.id,
            &target.command_id,
            &target.thread_id,
            &RunId::from("wrong-run"),
        )
        .await
        .is_err()
    );
    assert_eq!(persisted_start(&connection, &target), clean);

    for payload in [
        r#"{"type":"provider-turn.start","runId":"wrong-run"}"#,
        r#"{"type":"provider-turn.start","runId":"target-run","runId":"target-run"}"#,
    ] {
        connection
            .execute(
                "UPDATE orchestration_v2_effect_outbox SET payload_json=?1 WHERE effect_id=?2",
                (payload, target.id.as_str()),
            )
            .unwrap();
        let raw_before = persisted_start(&connection, &target);
        assert!(
            out.claim_fresh_scoped_start(
                &worker,
                &target.id,
                &target.command_id,
                &target.thread_id,
                &RunId::from("target-run"),
            )
            .await
            .is_err()
        );
        assert_eq!(persisted_start(&connection, &target), raw_before);
        assert_pending(&out, &sibling).await;
    }
}

#[tokio::test]
async fn fresh_start_requires_each_pristine_metadata_fact_independently() {
    let dir = fixture();
    let out = outbox(&dir);
    let worker = worker("fixture-worker");
    let connection = Connection::open(dir.path().join(DATABASE_FILE)).unwrap();
    for (index, mutation) in [
        "attempt_count=1",
        "lease_owner='lost-process'",
        "lease_expires_at='2026-12-07T01:00:01.000Z'",
        "completed_at='2026-12-07T01:00:01.000Z'",
        "last_error='outcome unknown'",
        "updated_at='2026-12-07T01:00:01.000Z'",
    ]
    .into_iter()
    .enumerate()
    {
        let run = format!("fixture-run-{index}");
        let target = start(
            &format!("fixture-command-{index}"),
            &format!("fixture-thread-{index}"),
            &run,
        );
        out.enqueue(std::slice::from_ref(&target)).await.unwrap();
        connection
            .execute(
                &format!("UPDATE orchestration_v2_effect_outbox SET {mutation} WHERE effect_id=?1"),
                [target.id.as_str()],
            )
            .unwrap();
        let raw_before = persisted_start(&connection, &target);
        assert!(
            fresh(&out, &worker, &target, &run).await.is_none(),
            "a pending row with {mutation} is not fresh"
        );
        assert_eq!(persisted_start(&connection, &target), raw_before);
    }
}
