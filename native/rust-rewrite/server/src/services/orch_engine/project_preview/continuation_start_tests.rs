//! Exercise exact fixture continuation startup without routing a live provider.
use super::*;
use rusqlite::params;

async fn fixture(
    finish: PreviewFinish,
) -> (PreviewStore, PreviewSend, PreviewSend, FirstSendOutcome) {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = PreviewSend::new(project, thread, Uuid::new_v4(), "Fixture first").unwrap();
    let next = PreviewSend::new(project, thread, Uuid::new_v4(), "Fixture second").unwrap();
    let mut store = PreviewStore::new().unwrap();
    store.register(&first).unwrap();
    assert!(store.admit(&first).unwrap());
    let active = store.start_deferred_turn(&first).await.unwrap();
    let outcome = store
        .settle_deferred_turn(&first, active, finish)
        .await
        .unwrap();
    (store, first, next, outcome)
}

fn run_state(store: &PreviewStore, send: &PreviewSend) -> (u64, String, u64, String, String) {
    let ids = send.target();
    store
        .db
        .connection()
        .query_row(
            "SELECT r.ordinal,r.status,a.attempt_ordinal,a.status,n.status
             FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_run_attempts a ON a.run_id=r.run_id
             JOIN orchestration_v2_projection_nodes n ON n.run_id=r.run_id
             WHERE r.thread_id=?1 AND r.run_id=?2 AND a.attempt_id=?3 AND n.node_id=?4",
            params![
                send.thread_id().as_str(),
                ids.run.as_str(),
                ids.attempt.as_str(),
                ids.root.as_str()
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap()
}

fn checkpoint_state(store: &PreviewStore, first: &PreviewSend) -> (String, u32, bool, bool) {
    store
        .db
        .connection()
        .query_row(
            "SELECT status,attempt_count,completed_at IS NOT NULL,last_error IS NOT NULL
             FROM orchestration_v2_effect_outbox
             WHERE thread_id=?1 AND effect_id=?2 AND effect_type='checkpoint.capture'",
            params![
                first.thread_id().as_str(),
                format!("effect:checkpoint.capture:{}", first.target().run)
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

fn event_count(store: &PreviewStore) -> u64 {
    store
        .db
        .connection()
        .query_row("SELECT count(*) FROM orchestration_events", [], |row| {
            row.get(0)
        })
        .unwrap()
}

async fn verify_passive_start(finish: PreviewFinish) {
    let (mut store, first, next, old_outcome) = fixture(finish).await;
    let previous = run_state(&store, &first);
    let provider_binding = |store: &PreviewStore| -> (String, String, String, u64) {
        store
            .db
            .connection()
            .query_row(
                "SELECT status,provider_session_id,json_extract(payload_json,'$.nativeThreadRef.nativeId'),last_run_ordinal
                 FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1",
                [next.target().provider_thread.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap()
    };
    let binding = provider_binding(&store);
    assert_eq!(binding.0, "idle");
    assert_eq!(
        checkpoint_state(&store, &first),
        ("pending".into(), 0, false, false)
    );

    assert!(store.admit_generated_continuation(&first, &next).unwrap());
    assert!(!store.admit_generated_continuation(&first, &next).unwrap());
    assert_eq!(
        checkpoint_state(&store, &first),
        ("cancelled".into(), 0, true, true)
    );
    assert_eq!(
        run_state(&store, &next),
        (2, "starting".into(), 1, "pending".into(), "pending".into())
    );
    let lease = store
        .claim_continuation_start(&first, &next)
        .await
        .unwrap()
        .expect("claim exact second Start through the ordinary outbox");
    let before = event_count(&store);

    let mut wrong_owner = lease.clone();
    wrong_owner.lease_owner = Some("not-the-lease-owner".into());
    assert!(
        store
            .prepare_continuation_start(&first, &next, &wrong_owner)
            .is_err()
    );
    let mut stale = lease.clone();
    stale.attempt_count += 1;
    assert!(
        store
            .prepare_continuation_start(&first, &next, &stale)
            .is_err()
    );
    assert_eq!(event_count(&store), before);

    // The stored prompt projection is not permission to substitute text.
    let conn = store.db.connection();
    let original_prompt: String = conn
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_messages WHERE message_id=?1",
            [next.message.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    conn.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=json_set(payload_json,'$.text','changed prompt') WHERE message_id=?1",
        [next.message.as_str()],
    )
    .unwrap();
    assert!(
        store
            .prepare_continuation_start(&first, &next, &lease)
            .is_err()
    );
    assert_eq!(event_count(&store), before);
    conn.execute(
        "UPDATE orchestration_v2_projection_messages SET payload_json=?1 WHERE message_id=?2",
        params![original_prompt, next.message.as_str()],
    )
    .unwrap();

    store
        .prepare_continuation_start(&first, &next, &lease)
        .unwrap();
    assert_eq!(event_count(&store), before + 5);
    assert_eq!(
        run_state(&store, &next),
        (2, "running".into(), 1, "running".into(), "running".into())
    );
    assert_eq!(
        provider_binding(&store),
        ("active".into(), binding.1, binding.2, 2)
    );
    // Passive preparation must not write a provider observation.
    let observations: u64 = store
        .db
        .connection()
        .query_row(
            "SELECT count(*) FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1",
            [next.thread_id().as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(observations, 1);
    assert!(
        store
            .prepare_continuation_start(&first, &next, &lease)
            .is_err()
    );
    assert_eq!(event_count(&store), before + 5);
    store.reopen().unwrap();
    assert_eq!(run_state(&store, &first), previous);
    assert_eq!(store.outcome(&first).unwrap(), Some(old_outcome));
}

#[tokio::test]
async fn prepares_second_generated_start_after_completion_without_rewriting_history() {
    verify_passive_start(PreviewFinish::Complete).await;
}

#[tokio::test]
async fn prepares_second_generated_start_after_reusable_stop_without_rewriting_history() {
    verify_passive_start(PreviewFinish::Stop).await;
}

#[tokio::test]
async fn late_projection_refusal_rolls_back_generated_checkpoint_cancellation() {
    let (store, first, next, _) = fixture(PreviewFinish::Complete).await;
    let before = event_count(&store);
    store
        .db
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER refuse_generated_continuation_message
             BEFORE INSERT ON orchestration_v2_projection_messages
             BEGIN SELECT RAISE(ABORT,'generated late assertion'); END;",
        )
        .unwrap();
    assert!(store.admit_generated_continuation(&first, &next).is_err());
    assert_eq!(event_count(&store), before);
    assert_eq!(
        checkpoint_state(&store, &first),
        ("pending".into(), 0, false, false)
    );
    store
        .db
        .connection()
        .execute_batch("DROP TRIGGER refuse_generated_continuation_message")
        .unwrap();
    assert!(store.admit_generated_continuation(&first, &next).unwrap());
    assert_eq!(
        checkpoint_state(&store, &first),
        ("cancelled".into(), 0, true, true)
    );
}

#[tokio::test]
async fn generated_second_adapter_reports_running_after_completion() {
    verify_second_running(PreviewFinish::Complete).await;
}

#[tokio::test]
async fn generated_second_adapter_reports_running_after_reusable_stop() {
    verify_second_running(PreviewFinish::Stop).await;
}

async fn verify_second_running(finish: PreviewFinish) {
    let (mut store, first, next, old_outcome) = fixture(finish).await;
    assert!(store.admit_generated_continuation(&first, &next).unwrap());
    let active = store
        .start_generated_continuation(&first, &next)
        .await
        .unwrap();
    assert_eq!(&active.command, next.command_id());
    assert_eq!(&active.thread, next.thread_id());
    let ids = next.target();
    let observation: (u64, String) = store
        .db
        .connection()
        .query_row(
            "SELECT ordinal,status FROM orchestration_v2_projection_provider_turns
             WHERE thread_id=?1 AND provider_thread_id=?2 AND node_id=?3 AND run_attempt_id=?4",
            params![
                next.thread_id().as_str(),
                ids.provider_thread.as_str(),
                ids.root.as_str(),
                ids.attempt.as_str()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(observation, (2, "running".into()));
    let start: (String, u64) = store
        .db
        .connection()
        .query_row(
            "SELECT status,attempt_count FROM orchestration_v2_effect_outbox
             WHERE thread_id=?1 AND effect_id=?2 AND command_id=?3",
            params![
                next.thread_id().as_str(),
                next.effect_id().as_str(),
                next.command_id().as_str()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(start, ("succeeded".into(), 1));
    assert!(
        store
            .start_generated_continuation(&first, &next)
            .await
            .is_err()
    );

    drop(active);
    store.reopen().unwrap();
    assert_eq!(store.outcome(&first).unwrap(), Some(old_outcome));
    assert_eq!(
        store.continuation_outcome(&first, &next).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
}
