//! Verify that refusing an invalid Stop projection rolls back its receipt,
//! event, and pending effect together.

#[allow(dead_code)]
#[path = "support/scripted_engine.rs"]
mod scripted_engine;

use serde_json::json;
use t3_native_server::services::{
    orch_engine::{
        command::ServerCommand,
        command_replay_sqlite::read_early_thread_replay,
        decide_run::stop::{ActiveInterrupt, plan_active_interrupt},
        decider::{DecideInput, RuntimePolicy},
        ids::{IdAllocator, Timestamp},
        outbox::Outbox,
        outbox_sqlite::SqliteOutbox,
        project_active_interrupt_sqlite::project_active_interrupt_request,
        store::CommitInput,
        store_sqlite::commit_single_thread,
    },
    orchestration::{db::DATABASE_FILE, events::EventStore},
};

const STOPPED_AT: &str = "2026-12-06T19:00:01.000Z";

#[tokio::test]
async fn refuses_foreign_turn_stale_attempt_or_occupied_ordinal_atomically() {
    let fixture = scripted_engine::start_fixture(vec![]).await;
    let ids = &fixture.ids;
    let thread = ids.thread.as_str();
    let command = ServerCommand::decode_client(&json!({
        "type": "run.interrupt",
        "commandId": "fixture-refused-stop",
        "threadId": thread,
        "runId": ids.run.as_str()
    }))
    .unwrap();
    let mut event_ids = IdAllocator::seeded(["fixture-refused-stop-event"]);
    let accepted_at = Timestamp::new(STOPPED_AT);
    let state = fixture.active_state();
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command: &command,
            now: accepted_at.clone(),
            ids: &mut event_ids,
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: ids.session.as_str(),
            supports_interrupt: true,
            next_turn_item_ordinal: 2,
        },
    )
    .unwrap();
    assert_eq!(plan.events.len(), 1);

    let event_store = EventStore::new(&fixture.db);
    let before = event_store.latest_agent_sequence(Some(thread)).unwrap();
    let assert_nothing_committed = || {
        assert_eq!(
            event_store.latest_agent_sequence(Some(thread)).unwrap(),
            before
        );
        assert!(
            read_early_thread_replay(&fixture.db, &command)
                .unwrap()
                .is_none()
        );
        let stop_items: u32 = fixture
            .db
            .connection()
            .query_row(
                "SELECT count(*) FROM orchestration_v2_projection_turn_items
                 WHERE thread_id = ?1 AND type = 'run_interrupt_request'",
                [thread],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stop_items, 0);
    };

    let mut foreign = plan.events.clone();
    foreign[0].payload["providerTurnId"] = json!("fixture-foreign-turn");
    let mut occupied_ordinal = plan.events.clone();
    occupied_ordinal[0].payload["ordinal"] = json!(1); // The first user item.
    for (events, attempt) in [
        (foreign.as_slice(), ids.attempt.clone()),
        (occupied_ordinal.as_slice(), ids.attempt.clone()),
        (plan.events.as_slice(), "fixture-stale-attempt".into()),
    ] {
        let result = commit_single_thread(
            &fixture.db,
            CommitInput {
                command: &command,
                accepted_at: accepted_at.clone(),
                events,
                effects: &plan.effects,
                cancel_unsettled: plan.cancel_unsettled.as_ref(),
            },
            |tx, stored| {
                project_active_interrupt_request(tx, &ids.text_binding(), &attempt, stored)
            },
        );
        assert!(result.is_err(), "invalid Stop unexpectedly committed");
        assert_nothing_committed();
    }

    let outbox = SqliteOutbox::with_clock(
        rusqlite::Connection::open(fixture.dir.path().join(DATABASE_FILE)).unwrap(),
        || STOPPED_AT.parse().unwrap(),
    );
    assert!(
        outbox
            .list_by_command_id(command.command_id())
            .await
            .unwrap()
            .is_empty(),
        "rolled-back Stop must not leave an outbox effect"
    );
}
