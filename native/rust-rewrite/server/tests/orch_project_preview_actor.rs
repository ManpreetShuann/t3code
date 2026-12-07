//! Exercise the generated project actor through its Send-safe address.
use t3_native_server::services::orch_engine::project_preview::{
    PreviewActor, PreviewActorStatus, PreviewError, PreviewFinish,
};
use uuid::Uuid;

#[tokio::test]
async fn configured_threads_are_the_only_admitted_scope() {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let outsider = Uuid::new_v4();
    let command = Uuid::new_v4();

    assert!(PreviewActor::new(Uuid::nil(), vec![thread]).await.is_err());
    assert!(PreviewActor::new(project, vec![]).await.is_err());
    assert!(
        PreviewActor::new(project, vec![thread, thread])
            .await
            .is_err()
    );
    assert!(PreviewActor::new(project, vec![Uuid::nil()]).await.is_err());
    assert!(
        PreviewActor::new(project, (0..9).map(|_| Uuid::new_v4()).collect())
            .await
            .is_err()
    );

    let actor = PreviewActor::new(project, vec![thread]).await.unwrap();
    assert!(
        actor
            .send(outsider, command, "Outside scope")
            .await
            .is_err()
    );
    assert!(actor.status(outsider, command).await.is_err());
    assert!(actor.first(outsider).await.is_err());
    assert!(
        actor
            .send(thread, Uuid::nil(), "Invalid command")
            .await
            .is_err()
    );
    assert!(
        actor
            .settle(outsider, command, PreviewFinish::Complete)
            .await
            .is_err()
    );
    assert!(actor.first(thread).await.unwrap().is_none());
    assert_eq!(
        actor.status(thread, command).await.unwrap(),
        PreviewActorStatus::Missing
    );
    assert!(matches!(
        actor.settle(thread, command, PreviewFinish::Complete).await,
        Err(_) | Ok(PreviewActorStatus::Missing)
    ));
    assert!(actor.first(thread).await.unwrap().is_none());
}

#[tokio::test]
async fn running_and_terminal_reads_are_exact_and_isolated_by_thread() {
    let project = Uuid::new_v4();
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    let command = Uuid::new_v4();
    let alternative = Uuid::new_v4();
    let actor = PreviewActor::new(project, vec![a, b]).await.unwrap();
    let prompt_a = "First thread: café\nsecond line";
    let prompt_b = "Same external command, another thread";

    assert_eq!(
        actor.send(a, command, prompt_a).await.unwrap(),
        PreviewActorStatus::Running
    );
    assert_eq!(
        actor.status(b, command).await.unwrap(),
        PreviewActorStatus::Missing
    );
    assert_eq!(
        actor.status(a, alternative).await.unwrap(),
        PreviewActorStatus::Missing
    );
    assert_eq!(
        actor.send(a, command, prompt_a).await.unwrap(),
        PreviewActorStatus::Running
    );
    assert!(actor.send(a, command, "Changed prompt").await.is_err());
    assert!(actor.send(a, alternative, prompt_a).await.is_err());
    assert_eq!(
        actor.send(b, command, prompt_b).await.unwrap(),
        PreviewActorStatus::Running
    );

    let running = actor.first(a).await.unwrap().unwrap();
    assert_eq!(running.command, command);
    assert_eq!(running.prompt, prompt_a);
    assert_eq!(running.status, PreviewActorStatus::Running);

    let completed = actor
        .settle(a, command, PreviewFinish::Complete)
        .await
        .unwrap();
    match &completed {
        PreviewActorStatus::Completed {
            reply,
            completed_at,
        } => {
            assert_eq!(reply, "Hello from the Rust preview.");
            assert!(completed_at.parse::<jiff::Timestamp>().is_ok());
        }
        other => panic!("expected durable completion, got {other:?}"),
    }
    assert_eq!(
        actor.status(b, command).await.unwrap(),
        PreviewActorStatus::Running
    );
    assert_eq!(
        actor.settle(b, command, PreviewFinish::Stop).await.unwrap(),
        PreviewActorStatus::Interrupted
    );
    for (thread, prompt, expected) in [
        (a, prompt_a, completed),
        (b, prompt_b, PreviewActorStatus::Interrupted),
    ] {
        let first = actor.first(thread).await.unwrap().unwrap();
        assert_eq!(first.command, command);
        assert_eq!(first.prompt, prompt);
        assert_eq!(first.status, expected);
        assert_eq!(actor.send(thread, command, prompt).await.unwrap(), expected);
        assert_eq!(actor.status(thread, command).await.unwrap(), expected);
    }
}

#[tokio::test]
async fn concurrent_spawned_finish_and_stop_have_one_terminal_authority() {
    let thread = Uuid::new_v4();
    let command = Uuid::new_v4();
    let actor = PreviewActor::new(Uuid::new_v4(), vec![thread])
        .await
        .unwrap();
    let address = actor.clone();
    assert_eq!(
        tokio::spawn(async move { address.send(thread, command, "One authority").await })
            .await
            .unwrap()
            .unwrap(),
        PreviewActorStatus::Running
    );

    let finish = actor.clone();
    let stop = actor.clone();
    let finish = tokio::spawn(async move {
        finish
            .settle(thread, command, PreviewFinish::Complete)
            .await
    });
    let stop = tokio::spawn(async move { stop.settle(thread, command, PreviewFinish::Stop).await });
    let results = [finish.await.unwrap(), stop.await.unwrap()];
    let observed = actor.status(thread, command).await.unwrap();
    assert!(matches!(
        observed,
        PreviewActorStatus::Completed { .. } | PreviewActorStatus::Interrupted
    ));
    assert!(results.iter().any(Result::is_ok));
    for result in results.into_iter().flatten() {
        assert_eq!(result, observed);
    }
    let first = actor.first(thread).await.unwrap().unwrap();
    assert_eq!(first.command, command);
    assert_eq!(first.prompt, "One authority");
    assert_eq!(first.status, observed);
}

#[tokio::test]
async fn automatic_completion_does_not_need_polling_or_overwrite_stop() {
    let project = Uuid::new_v4();
    let completing = Uuid::new_v4();
    let stopping = Uuid::new_v4();
    let command = Uuid::new_v4();
    let actor = PreviewActor::with_auto_completion(project, vec![completing, stopping])
        .await
        .unwrap();
    assert_eq!(
        actor
            .send(stopping, command, "Stop this turn")
            .await
            .unwrap(),
        PreviewActorStatus::Running
    );
    assert_eq!(
        actor
            .settle(stopping, command, PreviewFinish::Stop)
            .await
            .unwrap(),
        PreviewActorStatus::Interrupted
    );
    assert_eq!(
        actor
            .send(completing, command, "Complete without polling")
            .await
            .unwrap(),
        PreviewActorStatus::Running
    );
    // Leave both turns alone for longer than the fixed two-second deadline.
    tokio::time::sleep(std::time::Duration::from_millis(2300)).await;
    let completed = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        actor.status(completing, command),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(
        completed,
        PreviewActorStatus::Completed { ref reply, .. } if reply == "Hello from the Rust preview."
    ));
    assert_eq!(
        actor.status(stopping, command).await.unwrap(),
        PreviewActorStatus::Interrupted
    );
    assert_eq!(
        actor.first(completing).await.unwrap().unwrap().status,
        completed
    );
}

#[tokio::test]
async fn actor_exit_receipt_does_not_keep_the_disposable_worker_alive() {
    let actor = PreviewActor::new(Uuid::new_v4(), vec![Uuid::new_v4()])
        .await
        .unwrap();
    let exit = actor.exit_receipt();
    drop(actor);
    exit.await.unwrap();
}

#[tokio::test]
async fn two_turn_actor_keeps_exact_command_scope_and_dense_history() {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let other = Uuid::new_v4();
    let prior = Uuid::new_v4();
    let next = Uuid::new_v4();
    let actor = PreviewActor::with_two_generated_turns(project, vec![thread, other])
        .await
        .unwrap();
    assert!(actor.history(thread, None).await.unwrap().turns.is_empty());
    assert_eq!(
        actor.send(thread, prior, "First prompt").await.unwrap(),
        PreviewActorStatus::Running
    );
    assert_eq!(
        actor.send(thread, next, "Second prompt").await,
        Err(PreviewError::State)
    );
    assert_eq!(
        actor
            .settle(thread, prior, PreviewFinish::Stop)
            .await
            .unwrap(),
        PreviewActorStatus::Interrupted
    );
    assert_eq!(
        actor.send(thread, next, "Second prompt").await.unwrap(),
        PreviewActorStatus::Running
    );
    assert_eq!(
        actor
            .settle(thread, prior, PreviewFinish::Complete)
            .await
            .unwrap(),
        PreviewActorStatus::Interrupted
    );
    assert_eq!(
        actor.send(thread, prior, "First prompt").await.unwrap(),
        PreviewActorStatus::Interrupted
    );
    assert_eq!(
        actor.send(thread, prior, "Changed").await,
        Err(PreviewError::Conflict)
    );
    assert_eq!(
        actor.send(thread, next, "Changed").await,
        Err(PreviewError::Conflict)
    );
    assert_eq!(
        actor.send(thread, Uuid::new_v4(), "Third").await,
        Err(PreviewError::Conflict)
    );
    assert_eq!(
        actor.status(other, next).await.unwrap(),
        PreviewActorStatus::Missing
    );
    assert!(actor.history(thread, None).await.unwrap().turns.is_empty());
    assert!(matches!(
        actor
            .settle(thread, next, PreviewFinish::Complete)
            .await
            .unwrap(),
        PreviewActorStatus::Completed { .. }
    ));
    let history = actor.history(thread, None).await.unwrap();
    let [completed] = history.turns.as_slice() else {
        panic!("only the completed second turn belongs in history");
    };
    assert_eq!(completed.ordinal, 1);
    assert_eq!(completed.command_id, next.to_string());
    assert_eq!(completed.text, "Second prompt");
    assert!(
        actor
            .history(thread, Some(1))
            .await
            .unwrap()
            .turns
            .is_empty()
    );
    assert_eq!(
        actor.turn(thread, next).await.unwrap().unwrap().command,
        next
    );
    assert_eq!(
        actor
            .send(other, next, "Same external ID, other thread")
            .await
            .unwrap(),
        PreviewActorStatus::Running
    );
}
