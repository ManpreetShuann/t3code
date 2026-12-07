use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;
use t3_native_server::services::orch_engine::{effect, ids, outbox, outbox_sqlite, store, worker};
use t3_native_server::services::orchestration::db;

use effect::{EffectKind, EffectRequest, EffectStatus, PendingEffect};
use ids::{CommandId, EffectId, MessageId, ThreadId, Timestamp};
use outbox::{ClaimRequest, Outbox};
use outbox_sqlite::SqliteOutbox;
use store::BoxFut;
use worker::{ExecutionFailure, NonProviderExecutor, retry_delay_ms, run_once};

const FIRST: &str = "2026-12-06T17:00:00.000Z";
type Clock = Arc<Mutex<jiff::Timestamp>>;

fn clock() -> Clock {
    Arc::new(Mutex::new(FIRST.parse().unwrap()))
}

fn point(clock: &Clock, time: &str) {
    *clock.lock().unwrap() = time.parse().unwrap();
}

fn fixture() -> (tempfile::TempDir, Clock) {
    let dir = tempfile::tempdir().unwrap();
    db::Store::open(dir.path()).unwrap();
    (dir, clock())
}

fn connect(dir: &tempfile::TempDir) -> Connection {
    let connection = Connection::open(dir.path().join(db::DATABASE_FILE)).unwrap();
    connection.busy_timeout(Duration::from_secs(5)).unwrap();
    connection
}

fn box_at(dir: &tempfile::TempDir, clock: &Clock) -> SqliteOutbox {
    let clock = Arc::clone(clock);
    SqliteOutbox::with_clock(connect(dir), move || *clock.lock().unwrap())
}

fn pending(command: &str, thread: &str, tag: &str) -> PendingEffect {
    PendingEffect::deterministic(
        CommandId::from(command),
        ThreadId::from(thread),
        EffectRequest::bare(EffectKind::parse(tag).unwrap()),
    )
}

fn worker(id: &str) -> ClaimRequest {
    ClaimRequest {
        worker_id: id.into(),
        ..ClaimRequest::default()
    }
}

#[tokio::test]
async fn one_sqlite_claim_wins_and_settlement_is_fenced() {
    let (dir, _clock) = fixture();
    let a = SqliteOutbox::new(connect(&dir));
    let b = SqliteOutbox::new(connect(&dir));
    let effect = pending("cmd", "thread", "preview.cleanup");
    a.enqueue(&[effect.clone(), effect.clone()]).await.unwrap();
    assert_eq!(
        b.list_by_command_id(&effect.command_id)
            .await
            .unwrap()
            .len(),
        1
    );

    let wa = worker("a");
    let wb = worker("b");
    let (x, y) = tokio::join!(a.claim_next(&wa), b.claim_next(&wb));
    let winner: Vec<_> = [x.unwrap(), y.unwrap()].into_iter().flatten().collect();
    assert_eq!(winner.len(), 1);
    let row = &winner[0];
    assert_eq!(row.id, effect.id);
    assert_eq!(row.attempt_count, 1);
    assert_eq!(row.status, EffectStatus::Running);
    let owner = row.lease_owner.as_deref().unwrap();
    assert!(!a.succeed(&effect.id, "not-the-owner").await.unwrap());
    assert!(b.succeed(&effect.id, owner).await.unwrap());
    assert!(
        !a.retry(&effect.id, owner, "already terminal", 0)
            .await
            .unwrap()
    );
    assert_eq!(
        a.get(&effect.id).await.unwrap().unwrap().status,
        EffectStatus::Succeeded
    );
}

#[tokio::test]
async fn a_backed_off_effect_blocks_later_same_lane_work() {
    let (dir, clock) = fixture();
    let b = box_at(&dir, &clock);
    let lead = pending("lead", "thread", "preview.cleanup");
    let next = pending("next", "thread", "terminal.cleanup");
    let other = pending("other", "other", "preview.cleanup");
    let title = pending("title", "thread", "thread-title.generate");
    b.enqueue(&[lead.clone(), next.clone(), other.clone(), title.clone()])
        .await
        .unwrap();
    assert_eq!(
        b.claim_next(&worker("first")).await.unwrap().unwrap().id,
        lead.id
    );
    assert!(b.retry(&lead.id, "first", "retry", 1_000).await.unwrap());
    let capped = ClaimRequest {
        max_running_title_generations: Some(0),
        ..worker("next")
    };
    assert_eq!(b.claim_next(&capped).await.unwrap().unwrap().id, other.id);
    assert!(b.claim_next(&capped).await.unwrap().is_none());
    assert_eq!(
        b.next_claimable_at(Some(0)).await.unwrap(),
        Some(Timestamp::new("2026-12-06T17:00:01.000Z"))
    );
    assert_eq!(
        b.claim_next(&worker("title")).await.unwrap().unwrap().id,
        title.id
    );
    point(&clock, "2026-12-06T17:00:01Z");
    let row = b.claim_next(&capped).await.unwrap().unwrap();
    assert_eq!(row.id, lead.id);
    assert_eq!(row.attempt_count, 2);
    assert!(!b.fail(&lead.id, "first", "stale claimant").await.unwrap());
    assert!(b.succeed(&lead.id, "next").await.unwrap());
    assert_eq!(b.claim_next(&capped).await.unwrap().unwrap().id, next.id);
}

#[tokio::test]
async fn process_loss_after_reopen_cancels_every_old_start_and_requeues_only_running_safe_rows() {
    let (dir, clock) = fixture();
    let b = box_at(&dir, &clock);
    let safe = pending("a", "safe", "terminal.cleanup");
    let pending_safe =
        pending("later", "safe", "preview.cleanup").at(Timestamp::new("2026-12-07T17:00:00Z"));
    let spent_start = pending("b", "spent", "provider-turn.start");
    let running_start = pending("c", "bound", "provider-turn.start");
    let untouched_start = pending("d", "untouched", "provider-turn.start");
    let pending_bound = pending("later", "bound", "provider-turn.interrupt");
    b.enqueue(&[
        safe.clone(),
        pending_safe.clone(),
        spent_start.clone(),
        running_start.clone(),
        untouched_start.clone(),
        pending_bound.clone(),
    ])
    .await
    .unwrap();
    for expected in [&safe, &spent_start, &running_start] {
        let claimed = b.claim_next(&worker("old")).await.unwrap().unwrap();
        assert_eq!((&claimed.id, claimed.attempt_count), (&expected.id, 1));
    }
    assert!(
        b.retry(&spent_start.id, "old", "retry", 60_000)
            .await
            .unwrap()
    );
    drop(b);
    point(&clock, "2026-12-06T17:10:00Z");
    let a = box_at(&dir, &clock);
    let result = a.reconcile_after_process_loss().await.unwrap();
    assert_eq!((result.requeued, result.cancelled), (1, 4));
    for (e, generation) in [
        (spent_start, 1),
        (running_start, 1),
        (untouched_start, 0),
        (pending_bound, 0),
    ] {
        let cancelled = a.get(&e.id).await.unwrap().unwrap();
        assert_eq!(cancelled.status, EffectStatus::Cancelled);
        assert_eq!(cancelled.attempt_count, generation);
        assert!(cancelled.lease_owner.is_none());
        assert_eq!(
            cancelled.completed_at.as_ref().map(Timestamp::as_str),
            Some("2026-12-06T17:10:00.000Z")
        );
        assert!(!a.succeed(&e.id, "old").await.unwrap());
    }
    let requeued = a.get(&safe.id).await.unwrap().unwrap();
    assert_eq!(requeued.status, EffectStatus::Pending);
    assert!(requeued.lease_owner.is_none());
    assert_eq!(requeued.available_at.as_str(), "2026-12-06T17:10:00.000Z");
    let pending = a.get(&pending_safe.id).await.unwrap().unwrap();
    assert_eq!(pending.status, EffectStatus::Pending);
    assert_eq!(pending.available_at.as_str(), "2026-12-07T17:00:00.000Z");
    assert_eq!(
        a.reconcile_after_process_loss().await.unwrap(),
        outbox::Reconciled::default()
    );
    let row = a.claim_next(&worker("new")).await.unwrap().unwrap();
    assert_eq!((row.id, row.attempt_count), (safe.id.clone(), 2));
    assert!(!a.succeed(&safe.id, "old").await.unwrap());
    assert!(a.succeed(&safe.id, "new").await.unwrap());
    assert!(a.claim_next(&worker("new")).await.unwrap().is_none());
}

#[tokio::test]
async fn cancellation_settles_and_wakes_local_and_other_connections() {
    let (dir, clock) = fixture();
    let a = box_at(&dir, &clock);
    let b = box_at(&dir, &clock);
    let e = pending("a", "thread", "checkpoint.capture");
    a.enqueue(std::slice::from_ref(&e)).await.unwrap();
    assert!(
        a.has_unsettled_checkpoint_capture(&e.thread_id)
            .await
            .unwrap()
    );
    a.claim_next(&worker("claimed")).await.unwrap().unwrap();
    let cancelled_kinds = [e.request.kind];
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            a.await_settled(&e.id),
            a.await_cancellation(&e.id),
            b.cancel_unsettled(&e.thread_id, &cancelled_kinds, "User stopped"),
        )
    })
    .await
    .unwrap();
    result.0.unwrap();
    assert_eq!(result.2.unwrap(), vec![e.id.clone()]);
    assert!(
        !a.has_unsettled_checkpoint_capture(&e.thread_id)
            .await
            .unwrap()
    );
    assert!(!a.succeed(&e.id, "claimed").await.unwrap());
}

#[tokio::test]
async fn quarantine_unreadable_rows_and_advance_same_thread() {
    let (dir, clock) = fixture();
    let a = box_at(&dir, &clock);
    let bad = pending("a", "thread", "preview.cleanup");
    let good = pending("b", "thread", "terminal.cleanup");
    a.enqueue(&[bad.clone(), good.clone()]).await.unwrap();
    let conn = connect(&dir);
    conn.execute(
        "UPDATE orchestration_v2_effect_outbox SET payload_json='broken' WHERE effect_id=?1",
        [bad.id.as_str()],
    )
    .unwrap();
    assert_eq!(
        a.claim_next(&worker("worker")).await.unwrap().unwrap().id,
        good.id
    );
    let state: (String, Option<String>) = conn
        .query_row(
            "SELECT status,lease_owner FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
            [bad.id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, ("failed".into(), None));
}

#[tokio::test]
async fn caller_transaction_controls_visibility_and_pruning_keeps_failed_rows() {
    let (dir, clock) = fixture();
    let a = box_at(&dir, &clock);
    let mut caller = connect(&dir);
    let rolled_back = pending("not-persisted", "thread", "preview.cleanup");
    {
        let transaction = caller.transaction().unwrap();
        SqliteOutbox::enqueue_in(
            &transaction,
            std::slice::from_ref(&rolled_back),
            *clock.lock().unwrap(),
        )
        .unwrap();
        transaction.rollback().unwrap();
    }
    assert!(a.get(&rolled_back.id).await.unwrap().is_none());
    let success = pending("a", "thread", "preview.cleanup");
    let failed = pending("b", "thread", "terminal.cleanup");
    a.enqueue(&[success.clone(), failed.clone()]).await.unwrap();
    a.claim_next(&worker("a")).await.unwrap().unwrap();
    a.succeed(&success.id, "a").await.unwrap();
    a.claim_next(&worker("b")).await.unwrap().unwrap();
    a.fail(&failed.id, "b", "failure").await.unwrap();
    point(&clock, "2026-12-14T00:00:00Z");
    assert_eq!(a.prune_settled().await.unwrap(), 1);
    assert!(a.get(&success.id).await.unwrap().is_none());
    assert_eq!(
        a.get(&failed.id).await.unwrap().unwrap().status,
        EffectStatus::Failed
    );
}

#[tokio::test]
async fn continues_only_own_recovery_lane_and_reads_first_steer() {
    let (dir, clock) = fixture();
    let a = box_at(&dir, &clock);
    let continue_ = pending("a", "thread", "provider-runtime.continue");
    let other = pending("b", "thread", "terminal.cleanup");
    let mut first = pending("c", "other", "provider-turn.steer");
    first
        .request
        .arguments
        .insert("messageId".to_owned(), json!("message"));
    first
        .request
        .arguments
        .insert("ordinal".to_owned(), json!(1));
    let mut second = first.clone();
    second.id = EffectId::from("effect:b:provider-turn.steer");
    second
        .request
        .arguments
        .insert("ordinal".to_owned(), json!(2));
    a.enqueue(&[continue_, other.clone(), first.clone(), second])
        .await
        .unwrap();
    let req = ClaimRequest {
        exclude_restart_continuations: true,
        ..worker("general")
    };
    assert_eq!(a.claim_next(&req).await.unwrap().unwrap().id, other.id);
    let steer = a
        .first_steer(&first.thread_id, &MessageId::from("message"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(steer.id, first.id);
}

struct FailingExecutor(Mutex<usize>);

impl NonProviderExecutor for FailingExecutor {
    fn supports(&self, _: EffectKind) -> bool {
        true
    }

    fn execute<'a>(&'a self, _: &'a outbox::EffectRow) -> BoxFut<'a, Result<(), ExecutionFailure>> {
        Box::pin(async move {
            *self.0.lock().unwrap() += 1;
            Err(ExecutionFailure::Retryable("test failure".into()))
        })
    }
}

#[tokio::test]
async fn synthetic_worker_retries_then_fails_and_never_invokes_provider_effect() {
    let (dir, clock) = fixture();
    let a = box_at(&dir, &clock);
    let local = pending("a", "thread", "preview.cleanup");
    let provider = pending("provider", "thread", "provider-turn.start");
    a.enqueue(&[local.clone(), provider.clone()]).await.unwrap();
    let fake = FailingExecutor(Mutex::new(0));
    assert_eq!(
        (retry_delay_ms(1), retry_delay_ms(2), retry_delay_ms(40)),
        (100, 200, 30_000)
    );
    assert!(run_once(&a, &fake, None, 2).await.unwrap());
    let first = a.get(&local.id).await.unwrap().unwrap();
    assert_eq!(
        (first.attempt_count, first.status),
        (1, EffectStatus::Pending)
    );
    assert_eq!(first.available_at.as_str(), "2026-12-06T17:00:00.100Z");
    assert!(!run_once(&a, &fake, None, 2).await.unwrap());
    point(&clock, "2026-12-06T17:00:00.100Z");
    assert!(run_once(&a, &fake, None, 2).await.unwrap());
    assert_eq!(
        a.get(&local.id).await.unwrap().unwrap().status,
        EffectStatus::Failed
    );
    assert!(run_once(&a, &fake, None, 2).await.unwrap());
    assert_eq!(
        a.get(&provider.id).await.unwrap().unwrap().status,
        EffectStatus::Failed
    );
    assert_eq!(*fake.0.lock().unwrap(), 2);
}

#[tokio::test]
async fn only_conversation_rewind_can_pass_a_capture_and_title_cap_is_global() {
    let (dir, clock) = fixture();
    let a = box_at(&dir, &clock);
    let capture = pending("a", "thread", "checkpoint.capture");
    let mut rollback = pending("b", "thread", "provider-thread.rollback");
    let title = pending("c", "thread", "thread-title.generate");
    let other_title = pending("d", "another-thread", "thread-title.generate");
    a.enqueue(&[
        capture.clone(),
        rollback.clone(),
        title.clone(),
        other_title.clone(),
    ])
    .await
    .unwrap();

    let general = ClaimRequest {
        max_running_title_generations: Some(1),
        ..worker("general")
    };
    assert_eq!(
        a.claim_next(&general).await.unwrap().unwrap().id,
        capture.id
    );
    assert_eq!(a.claim_next(&general).await.unwrap().unwrap().id, title.id);
    assert!(a.claim_next(&general).await.unwrap().is_none());
    assert!(a.succeed(&title.id, "general").await.unwrap());
    assert_eq!(
        a.claim_next(&general).await.unwrap().unwrap().id,
        other_title.id
    );
    assert!(a.claim_next(&general).await.unwrap().is_none());

    // This distinct payload does not restore files and may pass the capture.
    rollback
        .request
        .arguments
        .insert("restoreFiles".into(), json!(false));
    let conn = connect(&dir);
    conn.execute(
        "UPDATE orchestration_v2_effect_outbox SET payload_json=?1 WHERE effect_id=?2",
        rusqlite::params![rollback.request.to_wire().to_string(), rollback.id.as_str()],
    )
    .unwrap();
    assert_eq!(
        a.claim_next(&general).await.unwrap().unwrap().id,
        rollback.id
    );
}

struct WaitingExecutor {
    started: tokio::sync::Notify,
}

impl NonProviderExecutor for WaitingExecutor {
    fn supports(&self, _: EffectKind) -> bool {
        true
    }

    fn execute<'a>(&'a self, _: &'a outbox::EffectRow) -> BoxFut<'a, Result<(), ExecutionFailure>> {
        Box::pin(async move {
            self.started.notify_one();
            std::future::pending::<Result<(), ExecutionFailure>>().await
        })
    }
}

#[tokio::test]
async fn worker_stops_a_live_synthetic_handler_when_cancellation_commits() {
    let (dir, clock) = fixture();
    let a = box_at(&dir, &clock);
    let b = box_at(&dir, &clock);
    let e = pending("a", "thread", "preview.cleanup");
    a.enqueue(std::slice::from_ref(&e)).await.unwrap();
    let fake = WaitingExecutor {
        started: tokio::sync::Notify::new(),
    };
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(run_once(&a, &fake, None, 2), async {
            fake.started.notified().await;
            b.cancel_unsettled(&e.thread_id, &[e.request.kind], "stop")
                .await
        })
    })
    .await
    .unwrap();
    assert!(result.0.unwrap());
    assert_eq!(result.1.unwrap(), vec![e.id.clone()]);
    let actual = a.get(&e.id).await.unwrap().unwrap();
    assert_eq!(actual.status, EffectStatus::Cancelled);
    assert!(actual.lease_owner.is_none());
}
