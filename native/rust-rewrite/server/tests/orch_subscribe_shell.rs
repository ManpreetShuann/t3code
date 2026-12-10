use serde_json::json;
use t3_native_server::services::orch_engine::subscribe_shell::{
    OWNED_TAGS, SHELL_REPLAY_PAYLOAD_BUDGET_BYTES, SHELL_RESUME_MAX_GAP, ShellReplayWindow,
    ShellResumePlan, ShellResumeStart, start_resume,
};

fn window(cursor: u64, head: u64, pruned: u64, http: bool) -> ShellReplayWindow {
    match start_resume(Some(cursor), head, pruned, http) {
        ShellResumeStart::CheckReplay(window) => window,
        other => panic!("expected stats check, got {other:?}"),
    }
}

#[test]
fn fresh_subscription_always_uses_socket_snapshot() {
    assert_eq!(OWNED_TAGS, ["orchestration.subscribeShell"]);
    for http in [false, true] {
        assert_eq!(
            start_resume(None, 42, 0, http),
            ShellResumeStart::Ready(ShellResumePlan::Snapshot)
        );
    }
}

#[test]
fn cursor_at_head_needs_no_read_even_when_pruning_is_farther_along() {
    assert_eq!(
        start_resume(Some(42), 42, 50, true),
        ShellResumeStart::Ready(ShellResumePlan::Replay {
            after_sequence: 42,
            through_sequence: 42,
        })
    );
}

#[test]
fn future_oversized_and_pruned_ranges_use_requested_fallback() {
    assert_eq!(SHELL_RESUME_MAX_GAP, 1_000);
    for (cursor, head, pruned) in [(u64::MAX, 1, 0), (20, 1_021, 0), (20, 30, 21)] {
        assert_eq!(
            start_resume(Some(cursor), head, pruned, false),
            ShellResumeStart::Ready(ShellResumePlan::Snapshot)
        );
        assert_eq!(
            start_resume(Some(cursor), head, pruned, true),
            ShellResumeStart::Ready(ShellResumePlan::SnapshotRequired)
        );
    }
    assert_eq!(
        ShellResumePlan::SnapshotRequired.resync_item(),
        Some(json!({"kind": "snapshot-required"}))
    );
    assert_eq!(ShellResumePlan::Snapshot.resync_item(), None);
}

#[test]
fn gap_payload_and_prune_boundaries_are_inclusive() {
    assert_eq!(SHELL_REPLAY_PAYLOAD_BUDGET_BYTES, 8_388_608);
    let replay = window(20, 1_020, 20, true);
    let budget = SHELL_REPLAY_PAYLOAD_BUDGET_BYTES;
    assert_eq!(replay.bounds(), (20, 1_020));
    assert_eq!(
        replay.admit_stored(budget + 1),
        Err(ShellResumePlan::SnapshotRequired)
    );
    let admitted = replay.admit_stored(budget).unwrap();
    assert_eq!(admitted.bounds(), (20, 1_020));
    assert_eq!(
        admitted.finish(20),
        ShellResumePlan::Replay {
            after_sequence: 20,
            through_sequence: 1_020,
        }
    );
    assert_eq!(admitted.finish(21), ShellResumePlan::SnapshotRequired);
    assert_eq!(
        window(20, 1_020, 20, false)
            .admit_stored(0)
            .unwrap()
            .finish(21),
        ShellResumePlan::Snapshot
    );
}
