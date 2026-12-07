//! Force the final checkpoint enqueue to fail after settlement has projected
//! all of its facts, then prove the original observed Stop remains intact.

#[allow(dead_code)]
#[path = "support/scripted_engine.rs"]
mod scripted_engine;
#[allow(dead_code)]
#[path = "support/scripted_engine_active_stop.rs"]
mod scripted_engine_active_stop;

use t3_native_server::services::{
    orch_engine::{
        ids::{IdAllocator, Timestamp},
        run_completion_sqlite::settle_ordinary_root_interruption,
    },
    orchestration::{db::Store, events::EventStore},
};

const SETTLED_AT: &str = "2026-12-06T19:00:04.000Z";
const ENQUEUE_FAILURE: &str = "fixture interrupted settlement enqueue refused";

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    high_water: i64,
    projections: [String; 5],
    stop_items: Vec<(String, String)>,
    checkpoint_effects: u32,
    materialized_checkpoints: u32,
}

fn snapshot(db: &Store, thread: &str, run: &str) -> Snapshot {
    let connection = db.connection();
    let projections = connection
        .query_row(
            "SELECT h.payload_json,r.payload_json,a.payload_json,n.payload_json,p.payload_json
             FROM orchestration_v2_projection_runs AS r
             JOIN orchestration_v2_projection_threads AS h ON h.thread_id=r.thread_id
             JOIN orchestration_v2_projection_run_attempts AS a ON a.run_id=r.run_id
             JOIN orchestration_v2_projection_nodes AS n
               ON n.run_id=r.run_id AND n.kind='root_turn'
             JOIN orchestration_v2_projection_provider_threads AS p
               ON p.provider_thread_id=r.provider_thread_id
             WHERE r.thread_id=?1 AND r.run_id=?2",
            [thread, run],
            |row| {
                Ok([
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ])
            },
        )
        .unwrap();
    let stop_items = connection
        .prepare(
            "SELECT type,payload_json FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND run_id=?2 AND type LIKE 'run_interrupt_%'
             ORDER BY ordinal",
        )
        .unwrap()
        .query_map([thread, run], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let (checkpoint_effects, materialized_checkpoints) = connection
        .query_row(
            "SELECT
               (SELECT count(*) FROM orchestration_v2_effect_outbox
                WHERE thread_id=?1 AND effect_type='checkpoint.capture'),
               (SELECT count(*) FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1)",
            [thread],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    Snapshot {
        high_water: EventStore::new(db)
            .latest_agent_sequence(Some(thread))
            .unwrap(),
        projections,
        stop_items,
        checkpoint_effects,
        materialized_checkpoints,
    }
}

#[tokio::test]
async fn checkpoint_enqueue_failure_rolls_back_interrupted_settlement_and_result() {
    let observed = scripted_engine_active_stop::prepare_interrupted_stop().await;
    let db = &observed.db;
    let ids = &observed.ids;
    let thread = ids.thread.as_str();
    let run = ids.run.as_str();
    let before = snapshot(db, thread, run);
    assert_eq!(before.stop_items.len(), 1);
    assert_eq!(before.stop_items[0].0, "run_interrupt_request");
    assert_eq!(before.checkpoint_effects, 0);
    assert_eq!(before.materialized_checkpoints, 0);

    db.connection()
        .execute_batch(&format!(
            "CREATE TEMP TRIGGER fixture_reject_interrupt_checkpoint
             BEFORE INSERT ON orchestration_v2_effect_outbox
             WHEN NEW.effect_type='checkpoint.capture'
             BEGIN
               SELECT RAISE(ABORT,'{ENQUEUE_FAILURE}');
             END;"
        ))
        .unwrap();
    let settle = || {
        settle_ordinary_root_interruption(
            db,
            &ids.completion_scope(),
            &ids.provider,
            &observed.terminal,
            &Timestamp::new(SETTLED_AT),
            &mut IdAllocator::seeded([
                "fixture-rollback-attempt",
                "fixture-rollback-result",
                "fixture-rollback-run",
                "fixture-rollback-node",
                "fixture-rollback-provider-thread",
            ]),
        )
    };
    let error = settle().unwrap_err();
    assert!(
        error.0.contains(ENQUEUE_FAILURE),
        "settlement must reach the final enqueue before being rejected: {error:?}"
    );
    assert_eq!(snapshot(db, thread, run), before);

    db.connection()
        .execute_batch("DROP TRIGGER fixture_reject_interrupt_checkpoint")
        .unwrap();
    let retried = settle().unwrap();
    assert_eq!(retried.len(), 5);
    let after = snapshot(db, thread, run);
    assert!(after.high_water > before.high_water);
    assert_eq!(after.stop_items.len(), 2);
    assert_eq!(after.stop_items[0], before.stop_items[0]);
    assert_eq!(after.stop_items[1].0, "run_interrupt_result");
    assert_eq!(after.checkpoint_effects, 1);
    assert_eq!(after.materialized_checkpoints, 0);
}
