//! A provider interruption updates the actual running turn, but does not
//! settle the app run or reassign its root, attempt, or provider thread.

#[allow(dead_code)]
#[path = "support/scripted_engine.rs"]
mod scripted_engine;

use serde_json::{Value, json};
use t3_native_server::services::{
    orch_engine::{
        event::{DomainEvent, EventBase, EventKind},
        ids::Timestamp,
        provider_turn_sqlite::persist_interrupted_provider_turn,
    },
    orchestration::{db::Store, events::EventStore},
};

const INTERRUPTED_AT: &str = "2026-12-06T19:00:01.000Z";

#[tokio::test]
async fn commits_one_interrupted_observation_without_settling_the_run() {
    let fixture = scripted_engine::start_fixture(vec![]).await;
    let ids = &fixture.ids;
    let binding = ids.text_binding();
    let thread = ids.thread.as_str();
    let turn = ids.provider_turn.as_str();
    let run = ids.run.as_str();

    let current_turn = |db: &Store| -> (String, Option<String>, Value) {
        db.connection()
            .query_row(
                "SELECT status,completed_at,payload_json
                 FROM orchestration_v2_projection_provider_turns
                 WHERE provider_turn_id=?1 AND thread_id=?2",
                [turn, thread],
                |row| {
                    let payload: String = row.get(2)?;
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        serde_json::from_str(&payload).unwrap(),
                    ))
                },
            )
            .unwrap()
    };
    let current_links = |db: &Store| -> (String, String, Value) {
        db.connection()
            .query_row(
                "SELECT h.active_provider_thread_id,r.status,r.payload_json
                 FROM orchestration_v2_projection_threads h
                 JOIN orchestration_v2_projection_runs r ON r.thread_id=h.thread_id
                 WHERE h.thread_id=?1 AND r.run_id=?2",
                [thread, run],
                |row| {
                    let payload: String = row.get(2)?;
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        serde_json::from_str(&payload).unwrap(),
                    ))
                },
            )
            .unwrap()
    };
    let seq = |db: &Store| {
        EventStore::new(db)
            .latest_agent_sequence(Some(thread))
            .unwrap()
    };

    let before_links = current_links(&fixture.db);
    assert_eq!(before_links.0, ids.provider_thread.as_str());
    assert_eq!(before_links.1, "running");
    assert_eq!(before_links.2["activeAttemptId"], ids.attempt.as_str());
    assert_eq!(before_links.2["rootNodeId"], ids.root.as_str());
    let before_turn = current_turn(&fixture.db);
    assert_eq!(before_turn.0, "running");
    assert_eq!(before_turn.1, None);
    let before_seq = seq(&fixture.db);
    let mut payload = before_turn.2.clone();
    payload["status"] = json!("interrupted");
    payload["completedAt"] = json!(INTERRUPTED_AT);
    let observation = DomainEvent::new(
        EventBase::server(
            "fixture-interrupted-turn-observation".into(),
            ids.thread.clone(),
            Timestamp::new(INTERRUPTED_AT),
        )
        .with_run(ids.run.clone())
        .with_node(ids.root.clone())
        .with_provider(binding.driver, ids.provider.clone())
        .with_raw_event("fixture-interrupted-turn-raw".into()),
        EventKind::parse("provider-turn.updated").unwrap(),
        payload,
    );

    let mut foreign_event = observation.clone();
    foreign_event.base.id = "fixture-foreign-interruption-observation".into();
    foreign_event.payload["providerThreadId"] = json!("fixture-foreign-provider-thread");
    assert!(
        persist_interrupted_provider_turn(&fixture.db, &binding, &ids.attempt, &foreign_event)
            .is_err()
    );
    assert!(
        persist_interrupted_provider_turn(
            &fixture.db,
            &binding,
            &"fixture-stale-attempt".into(),
            &observation
        )
        .is_err()
    );
    assert_eq!(seq(&fixture.db), before_seq);
    assert_eq!(current_links(&fixture.db), before_links);
    assert_eq!(current_turn(&fixture.db), before_turn);

    let stored =
        persist_interrupted_provider_turn(&fixture.db, &binding, &ids.attempt, &observation)
            .unwrap();
    let accepted_seq = seq(&fixture.db);
    assert!(accepted_seq > before_seq);
    assert_eq!(stored.sequence, accepted_seq as u64);
    assert!(stored.command_id.is_none());
    assert_eq!(stored.event, observation);

    // A distinct event ID must not bypass the running-to-interrupted fence.
    let mut duplicate = observation.clone();
    duplicate.base.id = "fixture-repeated-interruption-observation".into();
    duplicate.base.raw_event_id = Some("fixture-repeated-interruption-raw".into());
    assert!(
        persist_interrupted_provider_turn(&fixture.db, &binding, &ids.attempt, &duplicate).is_err()
    );
    assert_eq!(seq(&fixture.db), accepted_seq);

    let reopened = Store::open(fixture.dir.path()).unwrap();
    assert_eq!(seq(&reopened), accepted_seq);
    assert_eq!(current_links(&reopened), before_links);
    assert_eq!(
        current_turn(&reopened),
        (
            "interrupted".to_owned(),
            Some(INTERRUPTED_AT.to_owned()),
            observation.payload
        )
    );
}
