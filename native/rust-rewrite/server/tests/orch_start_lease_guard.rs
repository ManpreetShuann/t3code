use serde_json::json;
use t3_native_server::services::orch_engine::{
    effect::{EffectRequest, EffectStatus},
    ids::Timestamp,
    outbox::EffectRow,
};

use t3_native_server::services::orch_engine::start_lease_guard::{
    ExpectedStartClaim, require_claimed_start,
};

fn row() -> EffectRow {
    EffectRow {
        id: "effect:original:provider-turn.start:run-7".into(),
        command_id: "original".into(),
        thread_id: "thread-3".into(),
        request: EffectRequest::decode(&json!({"type":"provider-turn.start","runId":"run-7"}))
            .unwrap(),
        status: EffectStatus::Running,
        attempt_count: 2,
        available_at: Timestamp::default(),
        lease_owner: Some("worker-1".into()),
        created_at: Timestamp::default(),
        updated_at: Timestamp::default(),
        completed_at: None,
        last_error: None,
    }
}

fn check(row: &EffectRow) -> bool {
    require_claimed_start(
        row,
        ExpectedStartClaim {
            effect: &"effect:original:provider-turn.start:run-7".into(),
            thread: &"thread-3".into(),
            run: &"run-7".into(),
            worker_id: "worker-1",
            claim_attempt_count: 2,
        },
    )
    .is_ok()
}

#[test]
fn accepts_exact_claim_including_an_outbox_retry() {
    assert!(check(&row()));
}

#[test]
fn rejects_other_effect_thread_kind_and_run() {
    let mut effect = row();
    effect.id = "other-effect".into();
    assert!(!check(&effect));
    let mut effect = row();
    effect.thread_id = "other-thread".into();
    assert!(!check(&effect));

    for payload in [
        json!({"type":"provider-turn.restart","runId":"run-7"}),
        json!({"type":"provider-turn.start","runId":"other-run"}),
        json!({"type":"provider-turn.start","runId":7}),
        json!({"type":"provider-turn.start"}),
        json!({"type":"provider-turn.start","runId":"run-7","attemptId":"not-a-wire-field"}),
    ] {
        let mut effect = row();
        effect.request = EffectRequest::decode(&payload).unwrap();
        assert!(!check(&effect));
    }
}

#[test]
fn rejects_inactive_reclaimed_and_inconsistent_snapshots() {
    for status in [
        EffectStatus::Pending,
        EffectStatus::Succeeded,
        EffectStatus::Failed,
        EffectStatus::Cancelled,
    ] {
        let mut effect = row();
        effect.status = status;
        assert!(!check(&effect));
    }
    for owner in [None, Some("worker-2".into())] {
        let mut effect = row();
        effect.lease_owner = owner;
        assert!(!check(&effect));
    }
    for count in [0, 1, 3] {
        let mut effect = row();
        effect.attempt_count = count;
        assert!(!check(&effect));
    }
    let mut effect = row();
    effect.completed_at = Some(Timestamp::default());
    assert!(!check(&effect));
    let mut effect = row();
    effect.last_error = Some("a stale error".into());
    assert!(!check(&effect));
}

#[test]
fn rejects_malformed_or_unbounded_identity_even_when_both_sides_match() {
    for worker in ["".into(), " worker".into(), "\0".into(), "x".repeat(4097)] {
        let mut effect = row();
        effect.lease_owner = Some(worker.clone());
        let result = require_claimed_start(
            &effect,
            ExpectedStartClaim {
                effect: &effect.id,
                thread: &effect.thread_id,
                run: &"run-7".into(),
                worker_id: &worker,
                claim_attempt_count: effect.attempt_count,
            },
        );
        assert!(result.is_err());
    }
}
