//! Disposable integration coverage for the native project composer's
//! first-send bridge. No provider process, HTTP endpoint, or project catalog
//! is used; leasing a start alone does not settle its run.

use t3_native_server::services::orch_engine::{
    effect::EffectStatus,
    first_send_sqlite::FirstSendOutcome,
    project_preview::{PreviewSend, PreviewStore},
};
use uuid::Uuid;

#[tokio::test]
async fn first_send_replays_exactly_after_reopening_but_cannot_replace_the_prompt() {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let command = Uuid::new_v4();
    let first = PreviewSend::new(project, thread, command, "Test prompt Ω").unwrap();
    let changed = PreviewSend::new(project, thread, command, "Test prompt two").unwrap();
    let second = PreviewSend::new(project, thread, Uuid::new_v4(), "Different command").unwrap();
    let mut store = PreviewStore::new().unwrap();

    assert!(store.admit(&first).is_err());
    assert!(store.recover_first_outcome(project, thread).is_err());
    store.register(&first).unwrap();
    assert_eq!(store.recover_first_outcome(project, thread).unwrap(), None);
    assert_eq!(store.outcome(&first).unwrap(), None);
    assert!(
        store
            .claim_start(&first, "first-worker")
            .await
            .unwrap()
            .is_none()
    );

    assert!(store.admit(&first).unwrap());
    assert!(!store.admit(&first).unwrap());
    assert_eq!(
        store.outcome(&first).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
    store.reopen().unwrap();

    // A status reader after restart has path IDs but no original body.
    assert_eq!(
        store.recover_first_outcome(project, thread).unwrap(),
        Some((command, FirstSendOutcome::Pending)),
    );
    store.register(&first).unwrap();
    assert!(!store.admit(&first).unwrap());
    assert!(store.admit(&changed).is_err());
    assert!(store.outcome(&changed).is_err());
    assert!(store.admit(&second).is_err());
    assert_eq!(store.outcome(&second).unwrap(), None);
    assert!(
        store
            .claim_start(&second, "first-worker")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store.outcome(&first).unwrap(),
        Some(FirstSendOutcome::Pending)
    );

    let claimed = store
        .claim_start(&first, "first-worker")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, first.effect_id());
    assert_eq!(&claimed.command_id, first.command_id());
    assert_eq!(&claimed.thread_id, first.thread_id());
    assert_eq!(claimed.status, EffectStatus::Running);
    assert_eq!(claimed.attempt_count, 1);
    assert_eq!(claimed.lease_owner.as_deref(), Some("first-worker"));
    assert!(
        store
            .claim_start(&first, "second-worker")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn reused_external_command_uuid_does_not_alias_a_thread_or_lease() {
    let project = Uuid::new_v4();
    let command = Uuid::new_v4();
    let thread_a = Uuid::new_v4();
    let thread_b = Uuid::new_v4();
    let a = PreviewSend::new(project, thread_a, command, "Thread A prompt").unwrap();
    let b = PreviewSend::new(project, thread_b, command, "Thread B prompt").unwrap();
    let mut store = PreviewStore::new().unwrap();
    store.register(&a).unwrap();
    store.register(&b).unwrap();
    assert_ne!(a.command_id(), b.command_id());
    assert_ne!(a.effect_id(), b.effect_id());
    assert!(store.admit(&a).unwrap());
    assert_eq!(store.outcome(&b).unwrap(), None);
    assert_eq!(
        store.recover_first_outcome(project, thread_b).unwrap(),
        None
    );
    assert_eq!(
        store.recover_first_outcome(project, thread_a).unwrap(),
        Some((command, FirstSendOutcome::Pending)),
    );
    assert!(store.claim_start(&b, "worker-b").await.unwrap().is_none());
    assert!(store.admit(&b).unwrap());

    let b_start = store.claim_start(&b, "worker-b").await.unwrap().unwrap();
    assert_eq!(b_start.id, b.effect_id());
    assert_eq!(&b_start.command_id, b.command_id());
    assert_eq!(&b_start.thread_id, b.thread_id());

    // Taking B from the shared queue, even after reopening, must not take A.
    store.reopen().unwrap();
    for thread in [thread_a, thread_b] {
        assert_eq!(
            store.recover_first_outcome(project, thread).unwrap(),
            Some((command, FirstSendOutcome::Pending)),
        );
    }
    assert!(!store.admit(&a).unwrap());
    assert!(!store.admit(&b).unwrap());
    let a_start = store.claim_start(&a, "worker-a").await.unwrap().unwrap();
    assert_eq!(a_start.id, a.effect_id());
    assert_eq!(&a_start.command_id, a.command_id());
    assert_eq!(&a_start.thread_id, a.thread_id());
    assert_eq!(a_start.attempt_count, 1);
}

#[tokio::test]
async fn a_registered_thread_cannot_be_retargeted_to_another_project() {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let command = Uuid::new_v4();
    let original = PreviewSend::new(project, thread, command, "Original project").unwrap();
    let wrong_project = Uuid::new_v4();
    let wrong = PreviewSend::new(wrong_project, thread, command, "Original project").unwrap();
    let mut store = PreviewStore::new().unwrap();
    store.register(&original).unwrap();
    assert!(store.register(&wrong).is_err());
    assert!(store.admit(&wrong).is_err());
    assert!(store.admit(&original).unwrap());
    store.reopen().unwrap();

    assert!(store.outcome(&wrong).is_err());
    assert!(store.recover_first_outcome(wrong_project, thread).is_err());
    assert_eq!(
        store.recover_first_outcome(project, thread).unwrap(),
        Some((command, FirstSendOutcome::Pending)),
    );
    assert!(store.claim_start(&wrong, "wrong-worker").await.is_err());
    assert_eq!(
        store.outcome(&original).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
    let start = store
        .claim_start(&original, "worker")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(start.id, original.effect_id());
    assert_eq!(start.attempt_count, 1);
}
