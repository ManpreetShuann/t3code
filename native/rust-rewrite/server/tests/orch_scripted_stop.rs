//! Disposable scripted engine Stop integration tests.

#[path = "support/scripted_engine_stop.rs"]
mod scripted_engine_stop;

#[tokio::test]
async fn acknowledged_scripted_stop_replays_without_another_provider_call() {
    scripted_engine_stop::run().await;
}

#[tokio::test]
async fn process_loss_after_scripted_interrupt_does_not_requeue_the_lost_lease() {
    scripted_engine_stop::manually_drive_stop(false).await;
}
