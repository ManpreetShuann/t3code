#[path = "support/scripted_engine.rs"]
mod scripted_engine;

#[tokio::test]
async fn scripted_root_turn_text_and_completion_survive_reopen_without_executing_checkpoint() {
    let report = scripted_engine::run().await;
    assert_eq!(report.dispatch_events, 7);
    assert_eq!(report.replayed_events, 13);
    assert_eq!(report.reply, "Hello, fixture.");
}

#[path = "support/scripted_engine_active_stop.rs"]
mod scripted_engine_active_stop;

#[tokio::test]
async fn scripted_stop_delivers_to_the_same_started_turn_and_reopens() {
    scripted_engine_active_stop::run().await;
}
