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

#[tokio::test(flavor = "current_thread")]
async fn stale_first_stop_leaves_second_running_and_both_completed_reads_survive_reopen() {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let unrelated_thread = Uuid::new_v4();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut worker = Worker::new(project, vec![thread, unrelated_thread], Mode::WireTwo).unwrap();

    assert_eq!(
        worker.send(thread, first, "first").await.unwrap(),
        PreviewActorStatus::Running
    );
    let first_done = worker
        .settle(thread, first, PreviewFinish::Complete)
        .await
        .unwrap();
    assert!(matches!(&first_done, PreviewActorStatus::Completed { .. }));
    let first_page = worker.history(thread, None).unwrap();
    assert_eq!(first_page.turns.len(), 1);

    assert_eq!(
        worker.send(thread, second, "second").await.unwrap(),
        PreviewActorStatus::Running
    );
    let deadline = worker.next_deadline().unwrap();
    assert_eq!(
        worker
            .settle(thread, first, PreviewFinish::Stop)
            .await
            .unwrap(),
        first_done
    );
    assert_eq!(
        worker
            .settle(unrelated_thread, second, PreviewFinish::Stop)
            .await
            .unwrap(),
        PreviewActorStatus::Missing
    );
    worker.complete_due(thread, first).await;
    assert_eq!(
        worker.send(thread, second, "second").await.unwrap(),
        PreviewActorStatus::Running
    );
    assert_eq!(worker.next_deadline(), Some(deadline));
    assert_eq!(worker.history(thread, None).unwrap(), first_page);
    assert!(
        worker
            .history(unrelated_thread, None)
            .unwrap()
            .turns
            .is_empty()
    );

    let second_done = worker
        .settle(thread, second, PreviewFinish::Complete)
        .await
        .unwrap();
    assert!(matches!(&second_done, PreviewActorStatus::Completed { .. }));
    assert!(worker.next_deadline().is_none());
    assert!(worker.threads[&thread].wire_reusable.is_none());
    let full_page = worker.history(thread, None).unwrap();
    assert_eq!(full_page.turns.len(), 2);
    assert_eq!(full_page.turns[0], first_page.turns[0]);
    assert_eq!(full_page.turns[1].ordinal, 2);
    assert_eq!(full_page.turns[1].command_id, second.to_string());
    assert_eq!(full_page.turns[1].text, "second");

    worker.store.reopen().unwrap();
    assert_eq!(worker.history(thread, None).unwrap(), full_page);
    assert_eq!(worker.history(thread, Some(2)).unwrap(), first_page);
    for (command, prompt, done) in [
        (first, "first", first_done),
        (second, "second", second_done),
    ] {
        assert_eq!(worker.status(thread, command).unwrap(), done);
        assert_eq!(worker.send(thread, command, prompt).await.unwrap(), done);
        assert_eq!(
            worker
                .settle(thread, command, PreviewFinish::Stop)
                .await
                .unwrap(),
            done
        );
        assert!(matches!(
            worker.send(thread, command, "altered").await,
            Err(PreviewError::Conflict)
        ));
    }
    assert_eq!(worker.history(thread, None).unwrap(), full_page);
    assert_eq!(
        worker
            .store
            .db
            .connection()
            .query_row(
                "SELECT COUNT(*), SUM(CASE WHEN effect_type='provider-turn.start'
                                        AND status='succeeded' AND attempt_count=1
                                       THEN 1 ELSE 0 END)
             FROM orchestration_v2_effect_outbox
             WHERE effect_type IN ('provider-turn.start', 'provider-turn.interrupt')",
                [],
                |row| Ok((row.get::<_, u64>(0)?, row.get::<_, u64>(1)?)),
            )
            .unwrap(),
        (2, 2)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn wire_plan_restarts_its_revision_on_the_same_session_after_stop() {
    use crate::preview_wire_peer::{WIRE_PREVIEW_REPLY, WIRE_PREVIEW_STAGED_PREFIX};
    use serde_json::json;
    use std::sync::Arc;

    fn plan(revision: u64, first: &str, second: &str) -> Value {
        json!({"revision":revision,"steps":[
            {"text":"Read synthetic preview context","status":first},
            {"text":"Prepare the generated reply","status":second}
        ]})
    }

    async fn observe_plan(
        worker: &Worker,
        thread: Uuid,
        command: Uuid,
        revision: u64,
    ) -> ProvisionalStatus {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let status = worker.status_with_provisional(thread, command).unwrap();
                assert_eq!(status.0, PreviewActorStatus::Running);
                if let Some(plan) = &status.2 {
                    // The scripted peer emits its matching acknowledgement
                    // before publishing the plan or staged prefix.
                    assert!(status.3);
                    assert!(plan["revision"].as_u64().unwrap() <= revision);
                    if plan["revision"] == revision {
                        return status;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("fake peer must publish the requested plan revision")
    }

    fn wire_active(worker: &Worker, thread: Uuid) -> &WireActive {
        let RunningPreview::Wire(active) =
            &worker.threads[&thread].running.as_ref().unwrap().active
        else {
            panic!("expected an exact live wire turn");
        };
        active
    }

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut worker = Worker::new(project, vec![thread, sibling], Mode::WirePlan).unwrap();
    assert_eq!(
        worker.send(thread, first, "first").await.unwrap(),
        PreviewActorStatus::Running
    );
    let (session, first_provider_turn) = {
        let active = wire_active(&worker, thread);
        assert_eq!(active.progress_ordinal, 1);
        (Arc::clone(&active.session), active.provider_turn.clone())
    };
    let initial = observe_plan(&worker, thread, first, 1).await;
    assert_eq!(initial.1.as_deref(), Some(WIRE_PREVIEW_STAGED_PREFIX));
    assert_eq!(initial.2, Some(plan(1, "running", "pending")));
    let updated = observe_plan(&worker, thread, first, 2).await;
    assert_eq!(updated.1, initial.1);
    assert_eq!(updated.2, Some(plan(2, "completed", "completed")));
    assert_eq!(
        worker
            .settle(thread, first, PreviewFinish::Stop)
            .await
            .unwrap(),
        PreviewActorStatus::Interrupted
    );
    assert_eq!(
        worker.status_with_provisional(thread, first).unwrap(),
        (PreviewActorStatus::Interrupted, None, None, false)
    );
    assert!(worker.history(thread, None).unwrap().turns.is_empty());

    assert_eq!(
        worker.send(thread, second, "second").await.unwrap(),
        PreviewActorStatus::Running
    );
    {
        let active = wire_active(&worker, thread);
        assert!(Arc::ptr_eq(&active.session, &session));
        assert_ne!(active.provider_turn, first_provider_turn);
        assert_eq!(active.progress_ordinal, 2);
    }
    let fresh = observe_plan(&worker, thread, second, 1).await;
    assert_eq!(fresh.1, initial.1);
    assert_eq!(fresh.2, initial.2);
    for (probe_thread, probe_command, expected) in [
        (thread, first, PreviewActorStatus::Interrupted),
        (sibling, first, PreviewActorStatus::Missing),
        (sibling, second, PreviewActorStatus::Missing),
    ] {
        assert_eq!(
            worker
                .status_with_provisional(probe_thread, probe_command)
                .unwrap(),
            (expected, None, None, false)
        );
    }
    assert!(worker.history(thread, None).unwrap().turns.is_empty());

    let finished = worker
        .settle(thread, second, PreviewFinish::Complete)
        .await
        .unwrap();
    assert!(
        matches!(&finished, PreviewActorStatus::Completed { reply, .. } if reply == WIRE_PREVIEW_REPLY)
    );
    worker.store.reopen().unwrap();
    assert_eq!(
        worker.status_with_provisional(thread, second).unwrap(),
        (finished, None, None, false)
    );
    let history = worker.history(thread, None).unwrap();
    assert_eq!(history.turns.len(), 1);
    assert_eq!(history.turns[0].ordinal, 1); // Dense over completed replies only.
    assert_eq!(history.turns[0].command_id, second.to_string());
    assert_eq!(history.turns[0].text, "second");
    assert_eq!(history.turns[0].reply, WIRE_PREVIEW_REPLY);
    assert!(worker.history(sibling, None).unwrap().turns.is_empty());
}

async fn install_observed_first(
    worker: &mut Worker,
    thread: Uuid,
    command: Uuid,
    limit: PreviewPromptLimit,
    close: crate::preview_wire_peer::ObservedCloseOutcome,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    let send = PreviewSend::new_wire(worker.project, thread, command, "first").unwrap();
    let (adapter, observations) = crate::preview_wire_peer::open_preview_peer_with_observed_close(
        send.target().instance.clone(),
        super::super::PREVIEW_MODEL,
        crate::acp_transport::ProtocolGeneration::V2,
        &send.wire_native_session_id(),
        limit,
        close,
    )
    .unwrap();
    let active = wire_start::start_with_adapter(&worker.store, &send, adapter)
        .await
        .unwrap();
    let slot = worker.threads.get_mut(&thread).unwrap();
    assert!(slot.wire_first.is_none() && slot.running.is_none());
    slot.wire_first = Some((command, send));
    slot.running = Some(RunningTurn {
        command,
        active: RunningPreview::Wire(Box::new(active)),
        deadline: None,
    });
    observations
}

async fn wait_for_exact_close(count: &std::sync::atomic::AtomicUsize) {
    use std::sync::atomic::Ordering::Acquire;

    tokio::time::timeout(Duration::from_secs(2), async {
        while count.load(Acquire) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(count.load(Acquire), 1);
    })
    .await
    .expect("settled actor must deliver an exact close to its retained peer");
}

fn wire_effect_counts(worker: &Worker, thread: Uuid) -> (u64, u64, u64, u64) {
    worker
        .store
        .db
        .connection()
        .query_row(
            "SELECT COUNT(*),
                    COUNT(CASE WHEN effect_type='provider-turn.start'
                          AND status='succeeded' AND attempt_count=1 THEN 1 END),
                    COUNT(CASE WHEN effect_type='provider-turn.interrupt'
                          AND status='succeeded' AND attempt_count=1 THEN 1 END),
                    COUNT(CASE WHEN effect_type='checkpoint.capture' THEN 1 END)
               FROM orchestration_v2_effect_outbox WHERE thread_id=?1",
            [thread.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn rejected_wire_close_preserves_exact_completed_outcome_and_is_not_retried() {
    use crate::preview_wire_peer::{ObservedCloseOutcome, WIRE_PREVIEW_REPLY};
    use std::sync::atomic::Ordering::Acquire;

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let command = Uuid::new_v4();
    let mut worker = Worker::new(project, vec![thread], Mode::WirePreview).unwrap();
    let close = install_observed_first(
        &mut worker,
        thread,
        command,
        PreviewPromptLimit::One,
        ObservedCloseOutcome::Reject,
    )
    .await;

    assert_eq!(
        worker.status(thread, command).unwrap(),
        PreviewActorStatus::Running
    );
    assert_eq!(close.load(Acquire), 0);
    let settled = worker
        .settle(thread, command, PreviewFinish::Complete)
        .await
        .unwrap();
    assert!(
        matches!(&settled, PreviewActorStatus::Completed { reply, .. } if reply == WIRE_PREVIEW_REPLY)
    );
    wait_for_exact_close(&close).await;
    assert!(worker.threads[&thread].running.is_none());
    assert!(worker.threads[&thread].wire_reusable.is_none());
    let history = worker.history(thread, None).unwrap();
    assert_eq!(history.turns.len(), 1);
    assert_eq!(history.turns[0].command_id, command.to_string());
    assert_eq!(history.turns[0].reply, WIRE_PREVIEW_REPLY);
    assert_eq!(wire_effect_counts(&worker, thread), (2, 1, 0, 1));

    worker.store.reopen().unwrap();
    assert_eq!(worker.history(thread, None).unwrap(), history);
    assert_eq!(worker.status(thread, command).unwrap(), settled);
    assert_eq!(
        worker.send(thread, command, "first").await.unwrap(),
        settled
    );
    assert_eq!(
        worker
            .settle(thread, command, PreviewFinish::Stop)
            .await
            .unwrap(),
        settled
    );
    assert_eq!(wire_effect_counts(&worker, thread), (2, 1, 0, 1));
    assert_eq!(close.load(Acquire), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn two_wire_turns_keep_first_interrupted_session_and_close_after_final_completion() {
    use crate::preview_wire_peer::ObservedCloseOutcome;
    use std::sync::{Arc, atomic::Ordering::Acquire};

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut worker = Worker::new(project, vec![thread], Mode::WireTwo).unwrap();
    let close = install_observed_first(
        &mut worker,
        thread,
        first,
        PreviewPromptLimit::Two,
        ObservedCloseOutcome::Acknowledge,
    )
    .await;

    assert_eq!(
        worker
            .settle(thread, first, PreviewFinish::Stop)
            .await
            .unwrap(),
        PreviewActorStatus::Interrupted
    );
    let session = Arc::clone(
        &worker.threads[&thread]
            .wire_reusable
            .as_ref()
            .unwrap()
            .session,
    );
    assert_eq!(close.load(Acquire), 0);

    assert_eq!(
        worker.send(thread, second, "second").await.unwrap(),
        PreviewActorStatus::Running
    );
    let RunningPreview::Wire(active) = &worker.threads[&thread].running.as_ref().unwrap().active
    else {
        panic!("continuation must own the original wire session");
    };
    assert!(Arc::ptr_eq(&session, &active.session));
    assert_eq!(close.load(Acquire), 0);
    assert_eq!(
        worker
            .settle(thread, first, PreviewFinish::Stop)
            .await
            .unwrap(),
        PreviewActorStatus::Interrupted
    );
    assert_eq!(close.load(Acquire), 0);

    let settled = worker
        .settle(thread, second, PreviewFinish::Complete)
        .await
        .unwrap();
    assert!(matches!(&settled, PreviewActorStatus::Completed { .. }));
    wait_for_exact_close(&close).await;
    assert!(worker.threads[&thread].wire_reusable.is_none());
    worker.store.reopen().unwrap();
    assert_eq!(
        worker.status(thread, first).unwrap(),
        PreviewActorStatus::Interrupted
    );
    assert_eq!(
        worker.send(thread, second, "second").await.unwrap(),
        settled
    );
    let page = worker.history(thread, None).unwrap();
    assert_eq!(page.turns.len(), 1);
    assert_eq!(page.turns[0].command_id, second.to_string());
    assert_eq!(wire_effect_counts(&worker, thread), (5, 2, 1, 2));
    assert_eq!(close.load(Acquire), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn failed_wire_settlement_never_closes_the_unproven_terminal_session() {
    use crate::preview_wire_peer::ObservedCloseOutcome;
    use std::sync::atomic::Ordering::Acquire;

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let command = Uuid::new_v4();
    let mut worker = Worker::new(project, vec![thread], Mode::WirePreview).unwrap();
    let close = install_observed_first(
        &mut worker,
        thread,
        command,
        PreviewPromptLimit::One,
        ObservedCloseOutcome::Acknowledge,
    )
    .await;

    // Fail the durable terminal write after the peer has delivered completion.
    // The actor must not convert a terminal-looking wire frame into cleanup authority.
    worker
        .store
        .db
        .connection()
        .execute_batch(
            "CREATE TRIGGER deny_terminal_run_update
                BEFORE UPDATE ON orchestration_v2_projection_runs
                WHEN NEW.status='completed'
                BEGIN SELECT RAISE(ABORT, 'test terminal write failure'); END;",
        )
        .unwrap();
    assert_eq!(
        worker
            .settle(thread, command, PreviewFinish::Complete)
            .await
            .unwrap(),
        PreviewActorStatus::Failed
    );
    // A wrongly queued close would run on this same process-free event loop.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(close.load(Acquire), 0);
    assert!(worker.threads[&thread].wire_reusable.is_none());
    worker.store.reopen().unwrap();
    assert_eq!(
        worker.status(thread, command).unwrap(),
        PreviewActorStatus::Failed
    );
    assert!(worker.history(thread, None).unwrap().turns.is_empty());
    assert_eq!(wire_effect_counts(&worker, thread), (1, 1, 0, 0));
}

/// Wait for the same three frames that the actor must validate and settle,
/// without consuming them or running the actor's deadline loop. The wire
/// terminal is then buffered, but the SQLite outcome is still pending.
async fn wait_for_buffered_wire_completion(worker: &Worker, thread: Uuid) {
    let RunningPreview::Wire(active) = &worker.threads[&thread].running.as_ref().unwrap().active
    else {
        panic!("expected an exact live wire turn");
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while active.frames.len() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("fixture must buffer the complete terminal suffix");
    assert_eq!(active.frames.len(), 3);
}

#[tokio::test(flavor = "current_thread")]
async fn buffered_natural_wire_terminal_keeps_running_prefix_until_durable_settlement() {
    use crate::preview_wire_peer::{WIRE_PREVIEW_REPLY, WIRE_PREVIEW_STAGED_PREFIX};

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    let command = Uuid::new_v4();
    let mut worker = Worker::new(project, vec![thread, sibling], Mode::WireStream).unwrap();
    assert_eq!(
        worker.send(thread, command, "first").await.unwrap(),
        PreviewActorStatus::Running
    );

    wait_for_buffered_wire_completion(&worker, thread).await;
    assert_eq!(
        worker.status_with_provisional(thread, command).unwrap(),
        (
            PreviewActorStatus::Running,
            Some(WIRE_PREVIEW_STAGED_PREFIX.to_owned()),
            None,
            true,
        )
    );
    assert!(
        worker.history(thread, None).unwrap().turns.is_empty(),
        "wire completion alone must not expose durable history"
    );
    assert_eq!(
        worker.status_with_provisional(sibling, command).unwrap(),
        (PreviewActorStatus::Missing, None, None, false)
    );

    worker
        .threads
        .get_mut(&thread)
        .unwrap()
        .running
        .as_mut()
        .unwrap()
        .deadline = Some(Instant::now());
    worker.complete_due(thread, command).await;
    let (status, prefix, plan, acknowledged) =
        worker.status_with_provisional(thread, command).unwrap();
    assert!(
        matches!(&status, PreviewActorStatus::Completed { reply, .. } if reply == WIRE_PREVIEW_REPLY)
    );
    assert_eq!((prefix, plan, acknowledged), (None, None, false));
    let page = worker.history(thread, None).unwrap();
    assert_eq!(page.turns.len(), 1);
    assert_eq!(page.turns[0].reply, WIRE_PREVIEW_REPLY);
    worker.store.reopen().unwrap();
    assert_eq!(
        worker.status_with_provisional(thread, command).unwrap(),
        (status, None, None, false)
    );
    assert_eq!(worker.history(thread, None).unwrap(), page);
}

#[tokio::test(flavor = "current_thread")]
async fn refused_durable_wire_settlement_hides_the_retained_prefix() {
    use crate::preview_wire_peer::WIRE_PREVIEW_STAGED_PREFIX;

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let command = Uuid::new_v4();
    let mut worker = Worker::new(project, vec![thread], Mode::WireStream).unwrap();
    assert_eq!(
        worker.send(thread, command, "first").await.unwrap(),
        PreviewActorStatus::Running
    );
    wait_for_buffered_wire_completion(&worker, thread).await;
    assert_eq!(
        worker.status_with_provisional(thread, command).unwrap(),
        (
            PreviewActorStatus::Running,
            Some(WIRE_PREVIEW_STAGED_PREFIX.to_owned()),
            None,
            true,
        )
    );

    worker
        .store
        .db
        .connection()
        .execute_batch(
            "CREATE TRIGGER deny_staged_terminal_run_update
                BEFORE UPDATE ON orchestration_v2_projection_runs
                WHEN NEW.status='completed'
                BEGIN SELECT RAISE(ABORT, 'test refused final update'); END;",
        )
        .unwrap();
    assert_eq!(
        worker
            .settle(thread, command, PreviewFinish::Complete)
            .await
            .unwrap(),
        PreviewActorStatus::Failed
    );
    assert!(worker.threads[&thread].running.is_none());
    assert!(worker.threads[&thread].wire_reusable.is_none());
    assert_eq!(
        worker.status_with_provisional(thread, command).unwrap(),
        (PreviewActorStatus::Failed, None, None, false)
    );
    assert!(worker.history(thread, None).unwrap().turns.is_empty());
    worker.store.reopen().unwrap();
    assert_eq!(
        worker.status_with_provisional(thread, command).unwrap(),
        (PreviewActorStatus::Failed, None, None, false)
    );
    assert!(worker.history(thread, None).unwrap().turns.is_empty());
}
