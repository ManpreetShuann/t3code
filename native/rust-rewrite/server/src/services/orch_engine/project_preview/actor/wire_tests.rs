use super::*;

#[tokio::test(flavor = "current_thread")]
async fn failed_second_start_does_not_hide_first_exact_history_or_redeliver() {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut worker = Worker::new(project, vec![thread], Mode::WireTwo).unwrap();
    assert_eq!(
        worker.send(thread, first, "first").await.unwrap(),
        PreviewActorStatus::Running
    );

    // Invoke the same owner path as the automatic timer, without making the
    // test depend on queue ordering against a real-time Status request.
    worker
        .threads
        .get_mut(&thread)
        .unwrap()
        .running
        .as_mut()
        .unwrap()
        .deadline = Some(Instant::now());
    worker.complete_due(thread, first).await;
    let proven = worker.status(thread, first).unwrap();
    assert!(matches!(&proven, PreviewActorStatus::Completed { .. }));
    let expected = worker.history(thread, None).unwrap();
    assert_eq!(expected.turns.len(), 1);
    assert!(worker.threads[&thread].wire_reusable.is_some());

    // The first Start has already succeeded. Admission's INSERT of the
    // second effect still succeeds; only the subsequent claim fails.
    let exact_second = PreviewSend::new_wire(project, thread, second, "second").unwrap();
    // The outbox claims through its own connection to this disposable DB.
    worker
        .store
        .db
        .connection()
        .execute_batch(&format!(
            "CREATE TRIGGER fail_one_start_claim
             BEFORE UPDATE ON orchestration_v2_effect_outbox
             WHEN OLD.effect_id='{}' AND OLD.effect_type='provider-turn.start'
              AND OLD.status='pending' AND NEW.status='running'
             BEGIN SELECT RAISE(ABORT, 'test failed claim'); END;",
            exact_second.effect_id().as_str(),
        ))
        .unwrap();
    assert_eq!(
        worker.send(thread, second, "second").await.unwrap(),
        PreviewActorStatus::Failed
    );
    assert!(worker.threads[&thread].wire_reusable.is_none());
    assert!(worker.threads[&thread].running.is_none());
    assert_eq!(worker.status(thread, first).unwrap(), proven);
    assert_eq!(worker.history(thread, None).unwrap(), expected);

    // Even with the transient condition removed, neither a retry nor a fresh
    // third UUID may issue another provider side effect.
    worker
        .store
        .db
        .connection()
        .execute_batch("DROP TRIGGER fail_one_start_claim")
        .unwrap();
    assert_eq!(
        worker.send(thread, second, "second").await.unwrap(),
        PreviewActorStatus::Failed
    );
    assert!(matches!(
        worker.send(thread, second, "changed").await,
        Err(PreviewError::Conflict)
    ));
    assert!(matches!(
        worker.send(thread, Uuid::new_v4(), "third").await,
        Err(PreviewError::Conflict)
    ));
    assert_eq!(
        worker
            .store
            .db
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM orchestration_v2_effect_outbox
                 WHERE effect_type='provider-turn.start' AND status='pending' AND attempt_count=0",
                [],
                |row| row.get::<_, u64>(0),
            )
            .unwrap(),
        1
    );
    assert_eq!(worker.history(thread, None).unwrap(), expected);
}
