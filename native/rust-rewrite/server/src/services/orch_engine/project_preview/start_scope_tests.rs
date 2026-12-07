//! Exercise the generated-project pre-prompt check without ever opening an adapter.

use rusqlite::params;
use uuid::Uuid;

use super::{
    PreviewError, PreviewSend, PreviewStore,
    start::{self, DeliverySnapshot},
};
use crate::services::orch_engine::{
    outbox::EffectRow, run_start_sqlite::RunStartTarget,
    start_claim_delivery_sqlite::StartDeliveryClaim,
};

async fn prepare() -> (PreviewStore, PreviewSend, EffectRow) {
    let store = PreviewStore::new().unwrap();
    let send = PreviewSend::new(
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        "Generated scope probe",
    )
    .unwrap();
    store.register(&send).unwrap();
    assert!(store.admit(&send).unwrap());
    let lease = store
        .claim_start(&send, "generated-scope-test")
        .await
        .unwrap()
        .unwrap();
    store.prepare_claimed_start(&send, &lease).unwrap();
    (store, send, lease)
}

fn check(
    store: &PreviewStore,
    send: &PreviewSend,
    lease: &EffectRow,
) -> Result<DeliverySnapshot, PreviewError> {
    let target = send.target();
    start::check_delivery(
        store,
        send,
        &StartDeliveryClaim {
            effect: &lease.id,
            worker_id: lease.lease_owner.as_deref().unwrap(),
            claim_attempt_count: lease.attempt_count,
        },
        &RunStartTarget {
            thread: send.thread_id(),
            run: target.run,
            attempt: target.attempt,
            root_node: target.root,
            provider_thread: target.provider_thread,
            provider_session: &send.provider_session,
            instance: target.instance,
            driver: "acp",
        },
        lease,
    )
}

fn assert_no_provider_turn(store: &PreviewStore, send: &PreviewSend) {
    let count: u64 = store
        .db
        .connection()
        .query_row(
            "SELECT count(*) FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1",
            [send.thread_id().as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn pre_prompt_snapshot_refuses_same_effect_key_with_a_different_indexed_command() {
    let (store, send, lease) = prepare().await;
    let sibling = PreviewSend::new(
        send.project,
        Uuid::new_v4(),
        Uuid::new_v4(),
        "Generated sibling command",
    )
    .unwrap();
    store.register(&sibling).unwrap();
    assert!(store.admit(&sibling).unwrap());
    let conn = store.db.connection();
    let before = conn.total_changes();
    assert!(check(&store, &send, &lease).is_ok());
    assert_eq!(conn.total_changes(), before);
    assert_eq!(
        conn.execute(
            "UPDATE orchestration_v2_effect_outbox SET command_id=?1
             WHERE effect_id=?2 AND command_id=?3",
            params![
                sibling.command_id().as_str(),
                lease.id.as_str(),
                send.command_id().as_str(),
            ],
        )
        .unwrap(),
        1,
    );
    let after = conn.total_changes();
    assert!(matches!(
        check(&store, &send, &lease),
        Err(PreviewError::State)
    ));
    assert_eq!(conn.total_changes(), after);
    assert_no_provider_turn(&store, &send);
}

#[tokio::test]
async fn pre_prompt_snapshot_refuses_consistent_move_to_a_sibling_generated_project() {
    let (store, send, lease) = prepare().await;
    let sibling = PreviewSend::new(
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        "Generated sibling project",
    )
    .unwrap();
    store.register(&sibling).unwrap();
    let conn = store.db.connection();
    let before = conn.total_changes();
    assert!(check(&store, &send, &lease).is_ok());
    assert_eq!(conn.total_changes(), before);
    assert_eq!(
        conn.execute(
            "UPDATE orchestration_v2_projection_threads
             SET project_id=?1, payload_json=json_set(payload_json, '$.projectId', ?1)
             WHERE thread_id=?2 AND project_id=?3",
            params![
                sibling.project.to_string(),
                send.thread_id().as_str(),
                send.project.to_string(),
            ],
        )
        .unwrap(),
        1,
    );
    let after = conn.total_changes();
    assert!(matches!(
        check(&store, &send, &lease),
        Err(PreviewError::State)
    ));
    assert_eq!(conn.total_changes(), after);
    assert_no_provider_turn(&store, &send);
}
