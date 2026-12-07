use super::*;

#[tokio::test]
async fn original_history_is_scoped_to_the_two_turn_generated_owner() {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let actual = PreviewActor::with_two_generated_turns(project, vec![thread])
        .await
        .unwrap();
    assert_eq!(
        actual.original_bounded_history(Uuid::new_v4()).await,
        Ok(None)
    );
    let snapshot = actual
        .original_bounded_history(thread)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snapshot["projection"]["thread"]["id"], thread.to_string());
    assert_eq!(snapshot["projection"]["turnItems"], serde_json::json!([]));

    let other = PreviewActor::with_auto_completion(project, vec![thread])
        .await
        .unwrap();
    assert_eq!(
        other.original_bounded_history(thread).await,
        Err(PreviewError::Invalid)
    );
}

#[tokio::test]
async fn original_and_native_history_see_the_same_owner_settlement() {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let command = Uuid::new_v4();
    let actor = PreviewActor::with_two_generated_turns(project, vec![thread])
        .await
        .unwrap();
    let prompt = "A shared projection prompt";
    actor.send(thread, command, prompt).await.unwrap();
    let before = actor
        .original_bounded_history(thread)
        .await
        .unwrap()
        .unwrap();
    assert!(actor.history(thread, None).await.unwrap().turns.is_empty());
    assert!(matches!(
        actor
            .settle(thread, command, PreviewFinish::Complete)
            .await
            .unwrap(),
        PreviewActorStatus::Completed { .. }
    ));
    let native = actor.history(thread, None).await.unwrap();
    let after = actor
        .original_bounded_history(thread)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(native.turns.len(), 1);
    let items = after["projection"]["visibleTurnItems"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|row| row["item"]["type"] == "user_message" && row["item"]["text"] == prompt)
    );
    assert!(items.iter().any(|row| {
        row["item"]["type"] == "assistant_message" && row["item"]["text"] == native.turns[0].reply
    }));
    assert!(
        after["snapshotSequence"].as_u64().unwrap() > before["snapshotSequence"].as_u64().unwrap()
    );
}
