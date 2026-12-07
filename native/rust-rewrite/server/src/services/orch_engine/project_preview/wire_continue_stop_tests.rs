//! Deterministic second Stop tests using the owned, held process-free peer.
//! Never exposes a second turn or provider process to an HTTP caller.

use super::*;
use crate::{
    acp_transport::ProtocolGeneration,
    preview_wire_peer::{
        SecondPromptCancel, WIRE_PREVIEW_REPLY, open_preview_peer_with_held_second,
    },
};

#[derive(Clone, Copy)]
enum SecondStopCase {
    BufferedCompletion,
    ConfirmedCancel,
}

fn verify_exact_stop_rows(
    store: &PreviewStore,
    next: &PreviewSend,
    provider_turn: &ProviderTurnId,
    case: SecondStopCase,
) {
    let root = next.target();
    let command = format!("fixture-project:wire-stop:{}", next.command_id());
    let effect = format!("effect:{command}:provider-turn.interrupt:{provider_turn}");
    let conn = store.db.connection();
    let (receipt_count, effect_count, interrupt_item_count, reply_count): (u64, u64, u64, u64) =
        conn.query_row(
            "SELECT
                (SELECT COUNT(*) FROM orchestration_command_receipts
                 WHERE command_id=?1 AND aggregate_id=?2),
                (SELECT COUNT(*) FROM orchestration_v2_effect_outbox
                 WHERE command_id=?1 AND thread_id=?2 AND effect_type='provider-turn.interrupt'),
                (SELECT COUNT(*) FROM orchestration_v2_projection_turn_items
                 WHERE run_id=?3 AND thread_id=?2
                   AND type IN ('run_interrupt_request','run_interrupt_result')),
                (SELECT COUNT(*) FROM orchestration_v2_projection_messages
                 WHERE run_id=?3 AND thread_id=?2 AND role='assistant')",
            rusqlite::params![command, next.thread_id().as_str(), root.run.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    match case {
        SecondStopCase::BufferedCompletion => {
            assert_eq!(
                (
                    receipt_count,
                    effect_count,
                    interrupt_item_count,
                    reply_count
                ),
                (0, 0, 0, 1)
            );
        }
        SecondStopCase::ConfirmedCancel => {
            assert_eq!(
                (
                    receipt_count,
                    effect_count,
                    interrupt_item_count,
                    reply_count
                ),
                (1, 1, 2, 0)
            );
            let (status, attempts, lease_owner, completed_at, request): (
                String,
                u64,
                Option<String>,
                Option<String>,
                String,
            ) = conn
                .query_row(
                    "SELECT status, attempt_count, lease_owner, completed_at, payload_json
                     FROM orchestration_v2_effect_outbox
                     WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3",
                    rusqlite::params![effect, command, next.thread_id().as_str()],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(status, "succeeded");
            assert_eq!(attempts, 1);
            assert!(lease_owner.is_none());
            assert!(completed_at.is_some());
            let request: Value = serde_json::from_str(&request).unwrap();
            assert_eq!(
                request,
                json!({
                    "type":"provider-turn.interrupt",
                    "providerSessionId":next.provider_session.as_str(),
                    "providerThreadId":root.provider_thread.as_str(),
                    "providerTurnId":provider_turn.as_str()
                })
            );
        }
    }

    let (run_status, turn_status, run_terminal, turn_terminal, turn): (
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    ) = conn
        .query_row(
            "SELECT r.status, t.status, r.completed_at, t.completed_at, t.payload_json
             FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_provider_turns t
               ON t.thread_id=r.thread_id AND t.provider_thread_id=r.provider_thread_id
             WHERE r.run_id=?1 AND r.thread_id=?2 AND r.ordinal=2
               AND t.provider_turn_id=?3 AND t.ordinal=2 AND t.run_attempt_id=?4 AND t.node_id=?5",
            rusqlite::params![
                root.run.as_str(),
                next.thread_id().as_str(),
                provider_turn.as_str(),
                root.attempt.as_str(),
                root.root.as_str(),
            ],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(run_status, turn_status);
    match case {
        SecondStopCase::BufferedCompletion => assert_eq!(run_status, "completed"),
        SecondStopCase::ConfirmedCancel => assert_eq!(run_status, "interrupted"),
    }
    assert!(run_terminal.is_some());
    assert!(turn_terminal.is_some());
    let turn: Value = serde_json::from_str(&turn).unwrap();
    assert_eq!(turn.get("nativeTurnRef"), Some(&Value::Null));
    assert_eq!(
        turn["nativeThreadRef"],
        json!({
            "driver":"acp", "nativeId":next.wire_native_session_id(), "strength":"strong"
        })
    );
}

async fn verify_second_stop(first_finish: PreviewFinish, case: SecondStopCase) {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "First prompt").unwrap();
    let second = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "Second prompt").unwrap();
    let mut store = PreviewStore::new().unwrap();
    let (adapter, mut held) = open_preview_peer_with_held_second(
        first.target().instance.clone(),
        PREVIEW_MODEL,
        ProtocolGeneration::V2,
        &first.wire_native_session_id(),
        SecondPromptCancel::Confirm,
    )
    .unwrap();
    let mut active = wire_start::start_with_adapter(&store, &first, adapter)
        .await
        .unwrap();
    let first_outcome = match first_finish {
        PreviewFinish::Complete => {
            let completed = wire_finish::complete(&store, &first, &mut active)
                .await
                .unwrap();
            assert!(matches!(&completed, FirstSendOutcome::Completed { .. }));
            completed
        }
        PreviewFinish::Stop => {
            let stopped = wire_finish::stop(&store, &first, &mut active)
                .await
                .unwrap();
            assert_eq!(stopped, FirstSendOutcome::Interrupted);
            stopped
        }
    };
    let owner = Arc::clone(&active.session);
    let prior_turn = active.provider_turn.clone();
    let mut continued = wire_continue_start::start_next(&store, &first, &second, active)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&owner, &continued.session));
    assert_ne!(prior_turn, continued.provider_turn);
    let current_turn = continued.provider_turn.clone();
    held.wait_started().await.unwrap();

    let stopped = match case {
        SecondStopCase::BufferedCompletion => {
            // Consume only the separate witness receiver so Stop itself still
            // sees the complete previously buffered suffix on its receiver.
            let mut witness = continued.session.subscribe();
            held.release_natural().unwrap();
            let terminal = tokio::time::timeout(GENERATED_TURN_TIMEOUT, async {
                assert_eq!(
                    witness.recv().await.unwrap().kind.as_str(),
                    "message.updated"
                );
                assert_eq!(
                    witness.recv().await.unwrap().kind.as_str(),
                    "provider_turn.updated"
                );
                witness.recv().await.unwrap()
            })
            .await
            .expect("peer completed the released prompt");
            assert_eq!(terminal.kind.as_str(), "turn.terminal");
            assert_eq!(terminal.str_field("status"), Some("completed"));
            assert_eq!(
                terminal.str_field("providerTurnId"),
                Some(current_turn.as_str())
            );
            assert_eq!(terminal.field("runOrdinal"), Some(&json!(2)));
            wire_continue_stop::stop_next(&store, &first, &second, &mut continued)
                .await
                .unwrap()
        }
        SecondStopCase::ConfirmedCancel => {
            // Natural completion is held; success requires observing the
            // actual exact cancellation and completing the Stop path.
            let (stopped, observed_cancel) = tokio::join!(
                wire_continue_stop::stop_next(&store, &first, &second, &mut continued),
                held.wait_cancel()
            );
            observed_cancel.expect("peer observed an exact wire cancel");
            stopped.unwrap()
        }
    };
    match case {
        SecondStopCase::BufferedCompletion => assert!(matches!(
            &stopped,
            FirstSendOutcome::Completed { reply, .. } if reply == WIRE_PREVIEW_REPLY
        )),
        SecondStopCase::ConfirmedCancel => assert_eq!(stopped, FirstSendOutcome::Interrupted),
    }
    drop(continued);
    drop(owner);
    for reopen in [false, true] {
        if reopen {
            store.reopen().unwrap();
        }
        if first_finish == PreviewFinish::Stop {
            assert_eq!(
                store
                    .db
                    .connection()
                    .query_row(
                        "SELECT COUNT(*) FROM orchestration_v2_projection_messages
                     WHERE run_id=?1 AND thread_id=?2 AND role='assistant'",
                        [first.target().run.as_str(), first.thread_id().as_str()],
                        |row| row.get::<_, u64>(0),
                    )
                    .unwrap(),
                0,
                "a genuinely interrupted first turn must not publish assistant history"
            );
        }
        verify_exact_stop_rows(&store, &second, &current_turn, case);
        assert_eq!(
            store.outcome(&first).unwrap().as_ref(),
            Some(&first_outcome)
        );
        assert_eq!(
            wire_continue_finish::outcome(&store, &first, &second)
                .unwrap()
                .as_ref(),
            Some(&stopped)
        );
    }
}

#[tokio::test]
async fn wire_second_stop_uses_buffered_natural_completion_without_interrupt() {
    verify_second_stop(PreviewFinish::Complete, SecondStopCase::BufferedCompletion).await;
}

#[tokio::test]
async fn wire_second_stop_confirms_cancel_on_the_same_session() {
    verify_second_stop(PreviewFinish::Complete, SecondStopCase::ConfirmedCancel).await;
}

#[tokio::test]
async fn wire_second_stop_confirms_cancel_after_first_confirmed_stop() {
    verify_second_stop(PreviewFinish::Stop, SecondStopCase::ConfirmedCancel).await;
}

#[derive(Clone, Copy)]
enum StopFailure {
    LateEndTurn,
    RootRollback,
}

fn verify_pending_after_failed_stop(
    store: &PreviewStore,
    next: &PreviewSend,
    provider_turn: &ProviderTurnId,
) {
    let root = next.target();
    let next_stop = format!("fixture-project:wire-stop:{}", next.command_id());
    let checkpoint = format!("effect:checkpoint.capture:{}", root.run);
    let conn = store.db.connection();
    let unconfirmed: bool = conn
        .query_row(
            "SELECT EXISTS(
              SELECT 1
              FROM orchestration_v2_projection_runs r
              JOIN orchestration_v2_projection_provider_turns t
                ON t.thread_id=r.thread_id AND t.provider_thread_id=r.provider_thread_id
              JOIN orchestration_v2_effect_outbox e
                ON e.thread_id=r.thread_id AND e.command_id=?6
              WHERE r.run_id=?1 AND r.thread_id=?2 AND r.ordinal=2
                AND r.status='running' AND r.completed_at IS NULL
                AND t.provider_turn_id=?3 AND t.ordinal=2
                AND t.run_attempt_id=?4 AND t.node_id=?5
                AND t.status='running' AND t.completed_at IS NULL
                AND e.effect_type='provider-turn.interrupt' AND e.status='running'
                AND e.attempt_count=1 AND e.lease_owner IS NOT NULL
                AND e.completed_at IS NULL
                AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox q
                               WHERE q.thread_id=r.thread_id AND q.effect_id=?7)
                AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_messages m
                               WHERE m.thread_id=r.thread_id AND m.run_id=r.run_id
                                 AND m.role='assistant')
                AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items i
                               WHERE i.thread_id=r.thread_id AND i.run_id=r.run_id
                                 AND i.type='run_interrupt_result')
            )",
            rusqlite::params![
                root.run.as_str(),
                next.thread_id().as_str(),
                provider_turn.as_str(),
                root.attempt.as_str(),
                root.root.as_str(),
                next_stop,
                checkpoint,
            ],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        unconfirmed,
        "the claimed Stop must not be acknowledged or projected as terminal"
    );
}

async fn verify_failed_second_stop(failure: StopFailure) {
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "First prompt").unwrap();
    let second = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "Second prompt").unwrap();
    let mut store = PreviewStore::new().unwrap();
    let (adapter, mut held) = open_preview_peer_with_held_second(
        first.target().instance.clone(),
        PREVIEW_MODEL,
        ProtocolGeneration::V2,
        &first.wire_native_session_id(),
        match failure {
            StopFailure::LateEndTurn => SecondPromptCancel::LateEndTurn,
            StopFailure::RootRollback => SecondPromptCancel::Confirm,
        },
    )
    .unwrap();
    let mut active = wire_start::start_with_adapter(&store, &first, adapter)
        .await
        .unwrap();
    let first_outcome = wire_finish::complete(&store, &first, &mut active)
        .await
        .unwrap();
    let mut continued = wire_continue_start::start_next(&store, &first, &second, active)
        .await
        .unwrap();
    let current_turn = continued.provider_turn.clone();
    held.wait_started().await.unwrap();

    if let StopFailure::RootRollback = failure {
        let conn = store.db.connection();
        conn.execute_batch(
            "CREATE TEMP TABLE reject_second_stop_scope (run_id TEXT PRIMARY KEY);
             CREATE TEMP TRIGGER reject_second_run_interruption
              BEFORE UPDATE OF status ON main.orchestration_v2_projection_runs
              WHEN NEW.status='interrupted'
                AND NEW.run_id IN (SELECT run_id FROM reject_second_stop_scope)
              BEGIN SELECT RAISE(ABORT,'synthetic second interrupted root write failure'); END;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO reject_second_stop_scope VALUES (?1)",
            [second.target().run.as_str()],
        )
        .unwrap();
    }

    let (stopped, ()) = tokio::join!(
        wire_continue_stop::stop_next(&store, &first, &second, &mut continued),
        async {
            held.wait_cancel()
                .await
                .expect("peer observed exact cancel");
            if let StopFailure::LateEndTurn = failure {
                held.release_natural()
                    .expect("allow EndTurn only after wire cancel");
            }
        }
    );
    assert!(stopped.is_err());
    assert!(store.db.connection().is_autocommit());
    verify_pending_after_failed_stop(&store, &second, &current_turn);
    drop(continued);

    store.reopen().unwrap();
    verify_pending_after_failed_stop(&store, &second, &current_turn);
    assert_eq!(
        store.outcome(&first).unwrap().as_ref(),
        Some(&first_outcome)
    );
    assert_eq!(
        wire_continue_finish::outcome(&store, &first, &second).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
}

#[tokio::test]
async fn wire_second_stop_does_not_acknowledge_late_end_turn() {
    verify_failed_second_stop(StopFailure::LateEndTurn).await;
}

#[tokio::test]
async fn wire_second_stop_rolls_back_on_late_root_write_failure() {
    verify_failed_second_stop(StopFailure::RootRollback).await;
}
