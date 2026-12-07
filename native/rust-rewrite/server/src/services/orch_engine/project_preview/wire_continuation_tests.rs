//! Disposable ACP wire continuation admission, intentionally without a
//! second delivery. These tests never grant an HTTP caller a second turn.
use super::*;
use crate::services::{
    orch_engine::{
        continuation_sqlite::{ContinuationRequest, persist_wire_preview_continuation},
        ids::ProjectId,
        store_sqlite::SqliteCommitted,
    },
    orchestration::db::Stored,
};

fn admit(
    store: &PreviewStore,
    project: Uuid,
    prior: &PreviewSend,
    ordinal: u64,
    next: &PreviewSend,
) -> Stored<SqliteCommitted> {
    persist_wire_preview_continuation(
        &store.db,
        &next.command,
        ContinuationRequest {
            project: &ProjectId::new(project.to_string()),
            thread: next.thread_id(),
            message: &next.message,
            target: next.target(),
            prior_run: prior.target().run,
            prior_ordinal: ordinal,
            model: &model(),
            accepted_at: &now(),
        },
        &mut IdAllocator::random(),
    )
}

fn counts(store: &PreviewStore) -> (u64, u64, u64, u64) {
    store
        .db
        .connection()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM orchestration_command_receipts),
                    (SELECT COUNT(*) FROM orchestration_events),
                    (SELECT COUNT(*) FROM orchestration_v2_projection_provider_turns),
                    (SELECT COUNT(*) FROM orchestration_v2_effect_outbox)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
}

async fn verify_admission(finish: PreviewFinish) {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let id = Uuid::new_v4();
    let first = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "First prompt").unwrap();
    let second = PreviewSend::new_wire(project, thread, id, "Second prompt").unwrap();
    let mut store = PreviewStore::new().unwrap();
    let mut active = wire_start::start(&store, &first).await.unwrap();

    let running = counts(&store);
    assert!(admit(&store, project, &first, 1, &second).is_err());
    assert_eq!(counts(&store), running);
    let settled = match finish {
        PreviewFinish::Complete => {
            let outcome = wire_finish::complete(&store, &first, &mut active)
                .await
                .unwrap();
            assert!(matches!(outcome, FirstSendOutcome::Completed { .. }));
            outcome
        }
        PreviewFinish::Stop => {
            let outcome = wire_finish::stop(&store, &first, &mut active)
                .await
                .unwrap();
            assert_eq!(outcome, FirstSendOutcome::Interrupted);
            outcome
        }
    };

    let baseline = counts(&store);
    let unrelated_prior =
        PreviewSend::new_wire(project, thread, Uuid::new_v4(), "Never sent").unwrap();
    let fake = PreviewSend::new(project, thread, id, "Second prompt").unwrap();
    assert!(admit(&store, project, &unrelated_prior, 1, &second).is_err());
    assert!(admit(&store, Uuid::new_v4(), &first, 1, &second).is_err());
    assert!(admit(&store, project, &first, 2, &second).is_err());
    assert!(admit(&store, project, &first, 1, &fake).is_err());
    assert_eq!(counts(&store), baseline);

    // ACP does not assign a native turn ID to these text prompts. The
    // durable predecessor must retain an explicit null, not fabricate one
    // or silently accept a missing field.
    let connection = store.db.connection();
    let turn_id = active.provider_turn.as_str();
    let original: String = connection
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_turns
             WHERE provider_turn_id=?1",
            [turn_id],
            |row| row.get(0),
        )
        .unwrap();
    let with_payload = |payload: &str| {
        assert_eq!(
            connection
                .execute(
                    "UPDATE orchestration_v2_projection_provider_turns SET payload_json=?1
                     WHERE provider_turn_id=?2",
                    [payload, turn_id],
                )
                .unwrap(),
            1
        );
    };
    let prior_turn: Value = serde_json::from_str(&original).unwrap();
    assert_eq!(prior_turn.get("nativeTurnRef"), Some(&Value::Null));
    for fabricated in [
        Some(json!({"driver":"acp","nativeId":"fabricated-turn","strength":"strong"})),
        None,
    ] {
        let mut forged = prior_turn.clone();
        if let Some(native) = fabricated {
            forged["nativeTurnRef"] = native;
        } else {
            forged.as_object_mut().unwrap().remove("nativeTurnRef");
        }
        let forged = forged.to_string();
        with_payload(&forged);
        assert!(admit(&store, project, &first, 1, &second).is_err());
        assert_eq!(counts(&store), baseline);
        let still_forged: String = connection
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_provider_turns
                 WHERE provider_turn_id=?1",
                [turn_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(still_forged, forged);
    }
    with_payload(&original);

    let committed = admit(&store, project, &first, 1, &second).unwrap();
    assert!(committed.result.committed);
    let events = &committed.result.stored_events;
    assert_eq!(events.len(), 7);
    assert_eq!(events[0].event.payload["lastRunOrdinal"], 2);
    assert_eq!(
        events[0].event.payload["nativeThreadRef"],
        json!({"driver":"acp","nativeId":first.wire_native_session_id(),"strength":"strong"})
    );
    assert_eq!(
        events[0].event.payload["providerSessionId"].as_str(),
        Some(first.provider_session.as_str())
    );
    assert_eq!(events[1].event.payload["ordinal"], 2);
    assert_eq!(events[1].event.payload["status"], "starting");
    assert_eq!(events[2].event.payload["attemptOrdinal"], 1);
    assert_eq!(committed.cancelled_effect_ids.len(), 1);
    assert_eq!(
        committed.cancelled_effect_ids[0].as_str(),
        format!("effect:checkpoint.capture:{}", first.target().run)
    );
    let after = counts(&store);
    assert_eq!(after.2, baseline.2, "no second provider turn was delivered");
    assert_eq!(
        store
            .db
            .connection()
            .query_row(
                "SELECT status FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
                [second.effect_id().as_str()],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        "pending"
    );

    let changed = PreviewSend::new_wire(project, thread, id, "Changed retry").unwrap();
    let third = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "Third prompt").unwrap();
    let mut active = Some(active);
    for reopen in [false, true] {
        if reopen {
            drop(active.take());
            store.reopen().unwrap();
        }
        let replay = admit(&store, project, &first, 1, &second).unwrap();
        assert!(!replay.result.committed);
        assert_eq!(replay.result.sequence, committed.result.sequence);
        assert!(replay.cancelled_effect_ids.is_empty());
        assert!(admit(&store, project, &first, 1, &changed).is_err());
        assert!(admit(&store, project, &first, 1, &third).is_err());
        assert!(admit(&store, project, &second, 2, &third).is_err());
        assert_eq!(counts(&store), after);
        assert_eq!(store.outcome(&first).unwrap().as_ref(), Some(&settled));
    }
}

#[tokio::test]
async fn wire_admission_after_completed_turn() {
    verify_admission(PreviewFinish::Complete).await;
}

#[tokio::test]
async fn wire_admission_after_confirmed_stop() {
    verify_admission(PreviewFinish::Stop).await;
}
