//! Generated end-to-end turns share a disposable SQLite store. The only
//! provider behind this API is the in-process fixture, not a real process.

use t3_native_server::services::orch_engine::{
    first_send_sqlite::FirstSendOutcome,
    project_preview::{PreviewFinish, PreviewSend, PreviewStore},
};
use uuid::Uuid;

#[tokio::test]
async fn generated_completion_and_stop_settle_independent_threads_in_one_store() {
    let project = Uuid::new_v4();
    let completed_thread = Uuid::new_v4();
    let interrupted_thread = Uuid::new_v4();
    let command = Uuid::new_v4();
    let complete =
        PreviewSend::new(project, completed_thread, command, "First generated turn").unwrap();
    let interrupt = PreviewSend::new(
        project,
        interrupted_thread,
        command,
        "Second generated turn",
    )
    .unwrap();
    let mut store = PreviewStore::new().unwrap();

    for send in [&complete, &interrupt] {
        store.register(send).unwrap();
        assert!(store.admit(send).unwrap());
    }
    let completing = store
        .start_generated_turn(&complete, PreviewFinish::Complete)
        .await
        .unwrap();
    let stopping = store
        .start_generated_turn(&interrupt, PreviewFinish::Stop)
        .await
        .unwrap();

    // A provider start is not a completed output. Another Send on the same
    // receipt cannot start that turn again or change its completion mode.
    for thread in [completed_thread, interrupted_thread] {
        assert_eq!(
            store.recover_first_outcome(project, thread).unwrap(),
            Some((command, FirstSendOutcome::Pending)),
        );
    }
    assert!(
        store
            .start_generated_turn(&complete, PreviewFinish::Stop)
            .await
            .is_err()
    );

    let completed = store
        .finish_generated_turn(&complete, completing)
        .await
        .unwrap();
    match &completed {
        FirstSendOutcome::Completed {
            reply,
            completed_at,
        } => {
            assert_eq!(reply, "Hello from the Rust preview.");
            assert!(completed_at.parse::<jiff::Timestamp>().is_ok());
        }
        other => panic!("generated completion did not settle: {other:?}"),
    }
    assert_eq!(
        store
            .recover_first_outcome(project, interrupted_thread)
            .unwrap(),
        Some((command, FirstSendOutcome::Pending)),
    );

    let interrupted = store
        .finish_generated_turn(&interrupt, stopping)
        .await
        .unwrap();
    assert_eq!(interrupted, FirstSendOutcome::Interrupted);
    store.reopen().unwrap();
    assert_eq!(
        store
            .recover_first_outcome(project, completed_thread)
            .unwrap(),
        Some((command, completed)),
    );
    assert_eq!(
        store
            .recover_first_outcome(project, interrupted_thread)
            .unwrap(),
        Some((command, FirstSendOutcome::Interrupted)),
    );
    assert!(
        store
            .start_generated_turn(&interrupt, PreviewFinish::Complete)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_live_generated_handle_cannot_settle_another_threads_turn() {
    let project = Uuid::new_v4();
    let command = Uuid::new_v4();
    let a = PreviewSend::new(project, Uuid::new_v4(), command, "Generated A").unwrap();
    let b = PreviewSend::new(project, Uuid::new_v4(), command, "Generated B").unwrap();
    let mut store = PreviewStore::new().unwrap();
    for send in [&a, &b] {
        store.register(send).unwrap();
        assert!(store.admit(send).unwrap());
    }
    let active_a = store
        .start_generated_turn(&a, PreviewFinish::Complete)
        .await
        .unwrap();
    let active_b = store
        .start_generated_turn(&b, PreviewFinish::Stop)
        .await
        .unwrap();

    assert!(store.finish_generated_turn(&b, active_a).await.is_err());
    assert_eq!(store.outcome(&a).unwrap(), Some(FirstSendOutcome::Pending));
    assert_eq!(store.outcome(&b).unwrap(), Some(FirstSendOutcome::Pending));
    assert_eq!(
        store.finish_generated_turn(&b, active_b).await.unwrap(),
        FirstSendOutcome::Interrupted,
    );
    assert_eq!(store.outcome(&a).unwrap(), Some(FirstSendOutcome::Pending));
}
