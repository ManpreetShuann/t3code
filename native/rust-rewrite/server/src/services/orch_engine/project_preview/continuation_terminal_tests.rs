//! Drive both turns through the in-process fixture and the durable engine.
use super::*;
use rusqlite::params;

async fn start_pair(
    store: &mut PreviewStore,
    first_finish: PreviewFinish,
) -> (
    PreviewSend,
    PreviewSend,
    FirstSendOutcome,
    ActivePreviewTurn,
) {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = PreviewSend::new(project, thread, Uuid::new_v4(), "Unique first prompt").unwrap();
    let second = PreviewSend::new(project, thread, Uuid::new_v4(), "Unique second prompt").unwrap();
    store.register(&first).unwrap();
    assert!(store.admit(&first).unwrap());
    let live_first = store.start_deferred_turn(&first).await.unwrap();
    let first_outcome = store
        .settle_deferred_turn(&first, live_first, first_finish)
        .await
        .unwrap();
    assert!(store.admit_generated_continuation(&first, &second).unwrap());
    let live_second = store
        .start_generated_continuation(&first, &second)
        .await
        .unwrap();
    assert_eq!(
        store.continuation_outcome(&first, &second).unwrap(),
        Some(FirstSendOutcome::Pending),
    );
    (first, second, first_outcome, live_second)
}

fn run_facts(store: &PreviewStore, send: &PreviewSend) -> (String, String, String, String) {
    let ids = send.target();
    store
        .db
        .connection()
        .query_row(
            "SELECT r.payload_json,a.payload_json,n.payload_json,p.payload_json
         FROM orchestration_v2_projection_runs r
         JOIN orchestration_v2_projection_run_attempts a ON a.run_id=r.run_id
         JOIN orchestration_v2_projection_nodes n ON n.run_id=r.run_id
         JOIN orchestration_v2_projection_provider_turns p ON p.run_attempt_id=a.attempt_id
         WHERE r.thread_id=?1 AND r.run_id=?2 AND a.attempt_id=?3 AND n.node_id=?4",
            params![
                send.thread_id().as_str(),
                ids.run.as_str(),
                ids.attempt.as_str(),
                ids.root.as_str()
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
}

fn assistant_count(store: &PreviewStore, send: &PreviewSend) -> u64 {
    store
        .db
        .connection()
        .query_row(
            "SELECT count(*) FROM orchestration_v2_projection_messages
         WHERE thread_id=?1 AND run_id=?2 AND role='assistant'",
            params![send.thread_id().as_str(), send.target().run.as_str()],
            |row| row.get(0),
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

async fn verify_terminal(first_finish: PreviewFinish, second_finish: PreviewFinish) {
    let mut store = PreviewStore::new().unwrap();
    let (first, second, first_outcome, live_second) = start_pair(&mut store, first_finish).await;
    let previous = run_facts(&store, &first);
    let first_assistants = assistant_count(&store, &first);
    let outcome = store
        .settle_generated_continuation(&first, &second, live_second, second_finish)
        .await
        .unwrap_or_else(|err| panic!("{first_finish:?} then {second_finish:?}: {err}"));

    let (want_status, want_messages) = match (second_finish, &outcome) {
        (PreviewFinish::Complete, FirstSendOutcome::Completed { reply, .. }) => {
            assert!(!reply.is_empty());
            ("completed", 1)
        }
        (PreviewFinish::Stop, FirstSendOutcome::Interrupted) => ("interrupted", 0),
        (_, other) => panic!("unexpected generated continuation outcome: {other:?}"),
    };
    assert_eq!(assistant_count(&store, &second), want_messages);
    assert_eq!(assistant_count(&store, &first), first_assistants);
    assert_eq!(run_facts(&store, &first), previous);
    let current = run_facts(&store, &second);
    for payload in [&current.0, &current.1, &current.2, &current.3] {
        let decoded: Value = serde_json::from_str(payload).unwrap();
        assert_eq!(decoded["status"], want_status);
    }
    let provider: Value = serde_json::from_str(&current.3).unwrap();
    assert_eq!(provider["ordinal"], 2);

    let executed_checkpoints: u64 = store
        .db
        .connection()
        .query_row(
            "SELECT count(*) FROM orchestration_v2_effect_outbox
         WHERE thread_id=?1 AND effect_type='checkpoint.capture'
         AND (attempt_count<>0 OR status IN ('running','succeeded'))",
            [second.thread_id().as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(executed_checkpoints, 0);
    let captured_checkpoints: u64 = store
        .db
        .connection()
        .query_row(
            "SELECT count(*) FROM orchestration_v2_projection_checkpoints",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(captured_checkpoints, 0);

    store.reopen().unwrap();
    assert_eq!(store.outcome(&first).unwrap(), Some(first_outcome));
    assert_eq!(
        store.continuation_outcome(&first, &second).unwrap(),
        Some(outcome)
    );
    assert_eq!(run_facts(&store, &first), previous);
    assert_eq!(run_facts(&store, &second), current);
    let history = store
        .generated_history(&first, Some(&second), None)
        .unwrap();
    let expected = [
        (first_finish, first.prompt()),
        (second_finish, second.prompt()),
    ]
    .into_iter()
    .filter(|(finish, _)| *finish == PreviewFinish::Complete)
    .map(|(_, prompt)| prompt)
    .collect::<Vec<_>>();
    assert_eq!(
        history
            .turns
            .iter()
            .map(|turn| turn.text.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    assert!(
        history
            .turns
            .iter()
            .enumerate()
            .all(|(i, turn)| turn.ordinal == i as u64 + 1)
    );
    assert_eq!(history.before, None);
    let earlier = store
        .generated_history(&first, Some(&second), Some(2))
        .unwrap();
    assert_eq!(earlier.turns.len(), expected.len().min(1));
    let events = event_count(&store);
    assert!(!store.admit_generated_continuation(&first, &second).unwrap());
    assert!(
        store
            .start_generated_continuation(&first, &second)
            .await
            .is_err()
    );
    assert_eq!(event_count(&store), events);
}

#[tokio::test]
async fn second_generated_completion_after_first_completion_or_stop_is_durable() {
    for first in [PreviewFinish::Complete, PreviewFinish::Stop] {
        verify_terminal(first, PreviewFinish::Complete).await;
    }
}

#[tokio::test]
async fn second_generated_stop_after_first_completion_or_stop_is_durable() {
    for first in [PreviewFinish::Complete, PreviewFinish::Stop] {
        verify_terminal(first, PreviewFinish::Stop).await;
    }
}

#[tokio::test]
async fn generated_terminal_rejects_handle_from_another_store_without_mutation() {
    let mut target = PreviewStore::new().unwrap();
    let mut other = PreviewStore::new().unwrap();
    let (first, second, _, active) = start_pair(&mut target, PreviewFinish::Complete).await;
    let (other_first, other_second, _, other_active) =
        start_pair(&mut other, PreviewFinish::Complete).await;
    let target_events = event_count(&target);
    let other_events = event_count(&other);
    assert!(
        target
            .settle_generated_continuation(&first, &second, other_active, PreviewFinish::Complete)
            .await
            .is_err()
    );
    assert_eq!(event_count(&target), target_events);
    assert_eq!(event_count(&other), other_events);
    assert_eq!(
        target.continuation_outcome(&first, &second).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
    assert_eq!(
        other
            .continuation_outcome(&other_first, &other_second)
            .unwrap(),
        Some(FirstSendOutcome::Pending)
    );
    assert!(matches!(
        target
            .settle_generated_continuation(&first, &second, active, PreviewFinish::Complete)
            .await
            .unwrap(),
        FirstSendOutcome::Completed { .. }
    ));
}
