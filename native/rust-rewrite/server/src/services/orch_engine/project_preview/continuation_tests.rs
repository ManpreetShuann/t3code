//! Exercise dormant continuation admission against real disposable terminal states.
use super::*;
use crate::services::{
    orch_engine::{
        continuation_sqlite::{ContinuationRequest, persist_continuation},
        ids::{IdAllocator, ProjectId},
        store_sqlite::SqliteCommitted,
    },
    orchestration::db::Stored,
};

fn admit_next(
    store: &Store,
    project: Uuid,
    prior: &PreviewSend,
    prior_ordinal: u64,
    next: &PreviewSend,
) -> Stored<SqliteCommitted> {
    persist_continuation(
        store,
        &next.command,
        ContinuationRequest {
            project: &ProjectId::new(project.to_string()),
            thread: next.thread_id(),
            message: &next.message,
            target: next.target(),
            prior_run: prior.target().run,
            prior_ordinal,
            model: &model(),
            accepted_at: &now(),
        },
        &mut IdAllocator::random(),
    )
}

fn counts(store: &PreviewStore) -> (usize, usize, usize, usize, usize) {
    store
        .db
        .connection()
        .query_row(
            "SELECT (SELECT count(*) FROM orchestration_events),
                    (SELECT count(*) FROM orchestration_command_receipts),
                    (SELECT count(*) FROM orchestration_v2_projection_runs),
                    (SELECT count(*) FROM orchestration_v2_projection_messages),
                    (SELECT count(*) FROM orchestration_v2_effect_outbox)",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap()
}

async fn fixture(
    finish: PreviewFinish,
) -> (PreviewStore, Uuid, Uuid, PreviewSend, FirstSendOutcome) {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = PreviewSend::new(project, thread, Uuid::new_v4(), "Generated prior turn").unwrap();
    let mut store = PreviewStore::new().unwrap();
    store.register(&first).unwrap();
    assert!(store.admit(&first).unwrap());
    let active = store.start_deferred_turn(&first).await.unwrap();
    let second =
        PreviewSend::new(project, thread, Uuid::new_v4(), "Unaccepted during first").unwrap();
    let pending = counts(&store);
    assert!(admit_next(&store.db, project, &first, 1, &second).is_err());
    assert_eq!(counts(&store), pending);

    let settled = store
        .settle_deferred_turn(&first, active, finish)
        .await
        .unwrap();
    match finish {
        PreviewFinish::Complete => assert!(matches!(&settled, FirstSendOutcome::Completed { .. })),
        PreviewFinish::Stop => assert_eq!(settled, FirstSendOutcome::Interrupted),
    }
    store.reopen().unwrap();
    assert_eq!(store.outcome(&first).unwrap().as_ref(), Some(&settled));
    (store, project, thread, first, settled)
}

async fn verify_continuation(finish: PreviewFinish) {
    let (mut store, project, thread, first, _) = fixture(finish).await;
    let command = Uuid::new_v4();
    let second = PreviewSend::new(project, thread, command, "Generated next turn").unwrap();
    let before = counts(&store);

    // No false replay/receipt may leak across the project boundary or
    // authorize a stale predecessor ordinal.
    assert!(admit_next(&store.db, Uuid::new_v4(), &first, 1, &second).is_err());
    assert!(admit_next(&store.db, project, &first, 2, &second).is_err());
    let wrong_first = PreviewSend::new(project, thread, Uuid::new_v4(), "Never admitted").unwrap();
    assert!(admit_next(&store.db, project, &wrong_first, 1, &second).is_err());
    assert_eq!(counts(&store), before);

    let result = admit_next(&store.db, project, &first, 1, &second).unwrap();
    assert!(result.result.committed);
    let events = &result.result.stored_events;
    assert!(
        events
            .iter()
            .all(|row| row.command_id.as_ref() == Some(second.command_id()))
    );
    assert!(result.cancelled_effect_ids.is_empty());
    let (ordinal, state, initial_attempt): (u64, String, u64) = store
        .db
        .connection()
        .query_row(
            "SELECT r.ordinal,r.status,a.attempt_ordinal
             FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_run_attempts a ON a.run_id=r.run_id
             WHERE r.thread_id=?1 AND r.run_id=?2 AND a.attempt_id=?3",
            [
                thread.to_string(),
                second.target().run.to_string(),
                second.target().attempt.to_string(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (ordinal, state.as_str(), initial_attempt),
        (2, "starting", 1)
    );
    let predecessor_capture_is_pending = || {
        store
            .db
            .connection()
            .query_row(
                "SELECT EXISTS(
                   SELECT 1 FROM orchestration_v2_effect_outbox
                   WHERE thread_id=?1 AND effect_id=?2 AND effect_type='checkpoint.capture'
                     AND status='pending' AND attempt_count=0 AND lease_owner IS NULL
                     AND json_extract(payload_json,'$.runId')=?3
                     AND json_extract(payload_json,'$.scopeId')=?4
                 )",
                rusqlite::params![
                    first.thread_id().as_str(),
                    format!("effect:checkpoint.capture:{}", first.target().run),
                    first.target().run.as_str(),
                    first.target().checkpoint_scope.as_str(),
                ],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
    };
    assert!(predecessor_capture_is_pending());
    // The dormant writer does not bypass queue order to deliver the next
    // turn; the older inert checkpoint still blocks the exact scoped Start.
    assert!(
        store
            .outbox
            .claim_scoped_start(
                &ClaimRequest {
                    worker_id: "test-continuation".into(),
                    exclude_restart_continuations: true,
                    ..Default::default()
                },
                &second.effect_id(),
                second.command_id(),
                second.thread_id(),
            )
            .await
            .unwrap()
            .is_none()
    );
    assert!(predecessor_capture_is_pending());
    let (kind, status, attempts, run): (String, String, u64, String) = store
        .db
        .connection()
        .query_row(
            "SELECT effect_type,status,attempt_count,json_extract(payload_json,'$.runId')
             FROM orchestration_v2_effect_outbox
             WHERE thread_id=?1 AND command_id=?2 AND effect_id=?3",
            [
                thread.to_string(),
                second.command_id().to_string(),
                second.effect_id().to_string(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        (kind.as_str(), status.as_str(), attempts),
        ("provider-turn.start", "pending", 0)
    );
    assert_eq!(run, second.target().run.to_string());
    let after = counts(&store);
    assert_eq!(
        after,
        (
            before.0 + events.len(),
            before.1 + 1,
            before.2 + 1,
            before.3 + 1,
            before.4 + 1
        )
    );

    store.reopen().unwrap();
    let replay = admit_next(&store.db, project, &first, 1, &second).unwrap();
    assert!(!replay.result.committed);
    assert_eq!(replay.result.sequence, result.result.sequence);
    assert!(replay.result.stored_events.is_empty());
    let changed = PreviewSend::new(project, thread, command, "Changed retry").unwrap();
    assert!(admit_next(&store.db, project, &first, 1, &changed).is_err());
    assert!(admit_next(&store.db, Uuid::new_v4(), &first, 1, &second).is_err());
    let third = PreviewSend::new(project, thread, Uuid::new_v4(), "Not yet eligible").unwrap();
    assert!(admit_next(&store.db, project, &first, 1, &third).is_err());
    assert!(admit_next(&store.db, project, &second, 2, &third).is_err());
    assert_eq!(counts(&store), after);
}

#[tokio::test]
async fn dormant_second_turn_admits_and_replays_after_completed_first_turn() {
    verify_continuation(PreviewFinish::Complete).await;
}

#[tokio::test]
async fn dormant_second_turn_admits_and_replays_after_reusable_interruption() {
    verify_continuation(PreviewFinish::Stop).await;
}

#[tokio::test]
async fn failed_late_projection_rolls_back_events_receipt_and_effect() {
    let (store, project, thread, first, _) = fixture(PreviewFinish::Complete).await;
    let second = PreviewSend::new(project, thread, Uuid::new_v4(), "Retry after rollback").unwrap();
    let before = counts(&store);
    store
        .db
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER refuse_continuation_message
             BEFORE INSERT ON orchestration_v2_projection_messages
             BEGIN SELECT RAISE(ABORT,'synthetic late projection rejection'); END;",
        )
        .unwrap();
    assert!(admit_next(&store.db, project, &first, 1, &second).is_err());
    assert_eq!(counts(&store), before);
    store
        .db
        .connection()
        .execute_batch("DROP TRIGGER refuse_continuation_message")
        .unwrap();
    assert!(
        admit_next(&store.db, project, &first, 1, &second)
            .unwrap()
            .result
            .committed
    );
}

#[tokio::test]
async fn concurrent_distinct_continuations_admit_at_most_one_successor() {
    let (store, project, thread, first, _) = fixture(PreviewFinish::Complete).await;
    let a = PreviewSend::new(project, thread, Uuid::new_v4(), "First candidate").unwrap();
    let b = PreviewSend::new(project, thread, Uuid::new_v4(), "Second candidate").unwrap();
    let before = counts(&store);
    let create_connection = || {
        let db = Store::open(store.directory.path()).unwrap();
        db.connection()
            .busy_timeout(Duration::from_secs(2))
            .unwrap();
        db
    };
    let (a_db, b_db) = (create_connection(), create_connection());
    let barrier = std::sync::Barrier::new(2);
    let outcomes = std::thread::scope(|scope| {
        let launch = |db: Store, send: PreviewSend| {
            let barrier = &barrier;
            let first = &first;
            scope.spawn(move || {
                barrier.wait();
                admit_next(&db, project, first, 1, &send)
            })
        };
        let a = launch(a_db, a);
        let b = launch(b_db, b);
        [a.join().unwrap(), b.join().unwrap()]
    });
    let [winner] = outcomes
        .iter()
        .filter_map(|x| x.as_ref().ok())
        .collect::<Vec<_>>()[..]
    else {
        panic!("exactly one distinct continuation should win");
    };
    assert!(winner.result.committed);
    assert_eq!(outcomes.iter().filter(|x| x.is_err()).count(), 1);
    let after = counts(&store);
    assert_eq!(
        after,
        (
            before.0 + winner.result.stored_events.len(),
            before.1 + 1,
            before.2 + 1,
            before.3 + 1,
            before.4 + 1
        )
    );
}

#[tokio::test]
async fn a_global_effect_identity_collision_cannot_commit_a_receipt_without_owned_start() {
    let (store, project, thread, first, _) = fixture(PreviewFinish::Complete).await;
    let second = PreviewSend::new(project, thread, Uuid::new_v4(), "Scoped start only").unwrap();
    let source_effect = first.effect_id();
    let collided = second.effect_id();
    assert_eq!(
        store
            .db
            .connection()
            .execute(
                "INSERT INTO orchestration_v2_effect_outbox
                 (effect_id,command_id,thread_id,effect_type,payload_json,status,
                  attempt_count,available_at,created_at,updated_at)
                 SELECT ?1,'fixture-other-command','fixture-other-thread',
                        effect_type,payload_json,'pending',0,available_at,created_at,updated_at
                 FROM orchestration_v2_effect_outbox WHERE effect_id=?2",
                [collided.as_str(), source_effect.as_str()],
            )
            .unwrap(),
        1
    );

    let before = counts(&store);
    assert!(admit_next(&store.db, project, &first, 1, &second).is_err());
    assert_eq!(counts(&store), before);
    assert_eq!(
        store
            .db
            .connection()
            .query_row(
                "SELECT thread_id FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
                [collided.as_str()],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "fixture-other-thread"
    );
}

#[tokio::test]
async fn claimed_or_misbound_predecessor_checkpoint_is_not_a_safe_pending_exception() {
    let (store, project, thread, first, _) = fixture(PreviewFinish::Complete).await;
    let second = PreviewSend::new(project, thread, Uuid::new_v4(), "Checkpoint guard").unwrap();
    let checkpoint = format!("effect:checkpoint.capture:{}", first.target().run);
    let conn = store.db.connection();
    let original: String = conn
        .query_row(
            "SELECT payload_json FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND status='pending' AND attempt_count=0",
            [&checkpoint],
            |row| row.get(0),
        )
        .unwrap();
    let before = counts(&store);

    // Exercise states directly only in this isolated generated test DB.
    assert_eq!(
        conn.execute(
            "UPDATE orchestration_v2_effect_outbox SET attempt_count=1 WHERE effect_id=?1",
            [&checkpoint],
        )
        .unwrap(),
        1
    );
    assert!(admit_next(&store.db, project, &first, 1, &second).is_err());
    assert_eq!(counts(&store), before);

    assert_eq!(
        conn.execute(
            "UPDATE orchestration_v2_effect_outbox
             SET attempt_count=0,payload_json=json_set(payload_json,'$.scopeId','unrelated-scope')
             WHERE effect_id=?1",
            [&checkpoint],
        )
        .unwrap(),
        1
    );
    assert!(admit_next(&store.db, project, &first, 1, &second).is_err());
    assert_eq!(counts(&store), before);

    assert_eq!(
        conn.execute(
            "UPDATE orchestration_v2_effect_outbox SET payload_json=?2 WHERE effect_id=?1",
            [&checkpoint, &original],
        )
        .unwrap(),
        1
    );
    assert!(
        admit_next(&store.db, project, &first, 1, &second)
            .unwrap()
            .result
            .committed
    );
}
