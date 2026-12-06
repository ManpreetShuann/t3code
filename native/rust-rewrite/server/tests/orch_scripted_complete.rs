#[path = "support/scripted_engine.rs"]
mod scripted_engine;

#[tokio::test]
async fn scripted_root_turn_text_and_completion_survive_reopen_without_executing_checkpoint() {
    let report = scripted_engine::run().await;
    assert_eq!(report.dispatch_events, 7);
    assert_eq!(report.replayed_events, 13);
    assert_eq!(report.reply, "Hello, fixture.");
}
