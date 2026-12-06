#[path = "support/scripted_engine.rs"]
mod scripted_engine;

#[tokio::test]
async fn scripted_root_turn_text_and_completion_survive_reopen_without_executing_checkpoint() {
    assert_eq!(scripted_engine::run().await, 13);
}
