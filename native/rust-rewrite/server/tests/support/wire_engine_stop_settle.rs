//! Test-only settlement driven by the in-memory ACP peer's actual confirmation.

use serde_json::Value;
use t3_native_server::services::{
    orch_engine::{
        active_interrupt_ack_sqlite::acknowledge_claimed_active_interrupt,
        active_interrupt_claim_sqlite::InterruptDeliveryClaim,
        first_send_sqlite::FirstSendOutcome,
        ids::{EventId, IdAllocator, Timestamp},
        ingest::{
            PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope,
            normalize_interrupted_provider_turn, normalize_interrupted_root_terminal,
        },
        provider::AdapterEvent,
        provider_turn_sqlite::persist_interrupted_provider_turn,
        run_completion_sqlite::settle_ordinary_root_interruption,
        store_read_sqlite::read_command_events,
    },
    orchestration::{db::Store, events::EventStore},
};

use super::{
    wire_engine_peer::NATIVE_SESSION,
    wire_engine_start::{StartedFixture, read_fixture_outcome},
    wire_engine_stop_request::StopRequest,
};

fn counts() -> PendingNativeInputCounts {
    PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    }
}

fn outcome(store: &Store, fixture: &StartedFixture) -> FirstSendOutcome {
    read_fixture_outcome(store, fixture).unwrap().unwrap()
}

fn assert_absence(store: &Store, fixture: &StartedFixture) {
    let (assistant, checkpoints): (usize, usize) = store
        .connection()
        .query_row(
            "SELECT (
                SELECT COUNT(*) FROM orchestration_v2_projection_messages
                WHERE thread_id=?1 AND json_extract(payload_json,'$.role')='assistant'
             ), (
                SELECT COUNT(*) FROM orchestration_v2_projection_checkpoints
             )",
            [fixture.ids.thread.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((assistant, checkpoints), (0, 0));
}

fn assert_receipt_and_effect(store: &Store, request: &StopRequest, status: &str) {
    let events =
        read_command_events(&EventStore::new(store), request.command.command_id()).unwrap();
    let [stored] = events.as_slice() else {
        panic!("Stop must retain exactly one accepted request event");
    };
    assert_eq!(stored, &request.stored);
    assert_eq!(stored.event.payload["type"], "run_interrupt_request");
    assert_eq!(
        stored.event.payload["providerTurnId"],
        request.input.provider_turn_id.as_str()
    );
    assert_eq!(
        stored.event.payload["startedAt"],
        request.occurred_at.as_str()
    );
    let effect: (String, u32, Option<String>, Option<String>) = store
        .connection()
        .query_row(
            "SELECT status,attempt_count,lease_owner,completed_at
              FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND command_id=?2 AND effect_type='provider-turn.interrupt'",
            [
                request.effect.as_str(),
                request.command.command_id().as_str(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(effect.0, status);
    assert_eq!(effect.1, request.claim_attempt_count);
    match status {
        "running" => {
            assert_eq!(effect.2.as_deref(), Some(request.worker_id));
            assert!(effect.3.is_none());
        }
        "succeeded" => {
            assert!(effect.2.is_none());
            assert!(effect.3.is_some());
        }
        _ => panic!("unexpected expected interrupt effect state"),
    }
}

pub fn assert_stop_not_recorded(fixture: &StartedFixture, request: &StopRequest) {
    let reopened = Store::open(fixture.dir.path()).unwrap();
    assert_eq!(outcome(&reopened, fixture), FirstSendOutcome::Pending);
    assert_receipt_and_effect(&reopened, request, "running");
    assert_absence(&reopened, fixture);
    let (turn, result): (String, usize) = reopened
        .connection()
        .query_row(
            "SELECT status, (
                SELECT COUNT(*) FROM orchestration_v2_projection_turn_items
                 WHERE thread_id=?1 AND type='run_interrupt_result'
             ) FROM orchestration_v2_projection_provider_turns
                WHERE thread_id=?1 AND provider_turn_id=?2",
            [
                fixture.ids.thread.as_str(),
                fixture.ids.provider_turn.as_str(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(turn, "running");
    assert_eq!(result, 0);
}

/// Requires the exact live interrupt to have returned success. A durable
/// acknowledgement and the observed provider status do not themselves settle
/// the first send; independently ingest the correlated root terminal.
pub fn settle_stop(
    fixture: &StartedFixture,
    request: &StopRequest,
    provider_update: &AdapterEvent,
    terminal: &AdapterEvent,
) {
    assert_eq!(provider_update.kind.as_str(), "provider_turn.updated");
    let turn = provider_update.field("providerTurn").unwrap();
    assert_eq!(turn["status"], "interrupted");
    assert_eq!(turn.get("nativeTurnRef"), Some(&Value::Null));
    assert_eq!(turn["nativeThreadRef"]["nativeId"], NATIVE_SESSION);
    let ended_at = Timestamp::new(turn["completedAt"].as_str().unwrap());
    let ids = &fixture.ids;
    let binding = ids.text_binding();
    let claim = InterruptDeliveryClaim {
        effect: &request.effect,
        worker_id: request.worker_id,
        claim_attempt_count: request.claim_attempt_count,
    };
    let stale = InterruptDeliveryClaim {
        claim_attempt_count: claim.claim_attempt_count + 1,
        ..claim
    };
    let acknowledge_at = Timestamp::new(
        jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
    );
    assert!(
        acknowledge_claimed_active_interrupt(
            &fixture.db,
            &stale,
            &binding,
            &ids.attempt,
            &ids.session,
            &acknowledge_at,
        )
        .is_err()
    );
    assert_stop_not_recorded(fixture, request);
    acknowledge_claimed_active_interrupt(
        &fixture.db,
        &claim,
        &binding,
        &ids.attempt,
        &ids.session,
        &acknowledge_at,
    )
    .unwrap();
    assert_eq!(outcome(&fixture.db, fixture), FirstSendOutcome::Pending);
    assert!(
        acknowledge_claimed_active_interrupt(
            &fixture.db,
            &claim,
            &binding,
            &ids.attempt,
            &ids.session,
            &acknowledge_at,
        )
        .is_err()
    );

    let observation = normalize_interrupted_provider_turn(
        ids.text_binding(),
        &ids.provider,
        provider_update,
        ProviderTurnUpdateScope {
            attempt: &ids.attempt,
            ordinal: 1,
            native_turn_id: None,
            native_thread_id: Some(NATIVE_SESSION),
            pending: counts(),
        },
        ProviderTurnEventStamp {
            event_id: EventId::new("wire-interrupted-provider-turn"),
            raw_event_id: None,
            occurred_at: ended_at.clone(),
        },
    )
    .unwrap();
    assert!(
        normalize_interrupted_root_terminal(
            ids.text_binding(),
            &ids.provider,
            terminal,
            1,
            counts()
        )
        .unwrap()
        .is_empty()
    );
    let mut too_early = IdAllocator::seeded(["wire-unissued-before-observation"]);
    assert!(
        settle_ordinary_root_interruption(
            &fixture.db,
            &ids.completion_scope(),
            &ids.provider,
            terminal,
            &ended_at,
            &mut too_early,
        )
        .is_err()
    );
    assert_eq!(too_early.issued(), 0);
    persist_interrupted_provider_turn(&fixture.db, &binding, &ids.attempt, &observation).unwrap();
    assert_eq!(outcome(&fixture.db, fixture), FirstSendOutcome::Pending);
    let settled = settle_ordinary_root_interruption(
        &fixture.db,
        &ids.completion_scope(),
        &ids.provider,
        terminal,
        &ended_at,
        &mut IdAllocator::seeded([
            "wire-interrupted-run",
            "wire-interrupted-node",
            "wire-interrupted-provider-thread",
            "wire-interrupted-attempt",
            "wire-interrupted-result",
        ]),
    )
    .unwrap();
    assert_eq!(settled.len(), 5);
    assert_eq!(settled[1].event.payload["type"], "run_interrupt_result");

    let reopened = Store::open(fixture.dir.path()).unwrap();
    assert_eq!(outcome(&reopened, fixture), FirstSendOutcome::Interrupted);
    assert_receipt_and_effect(&reopened, request, "succeeded");
    assert_absence(&reopened, fixture);
    let result: (String, String) = reopened
        .connection()
        .query_row(
            "SELECT status, payload_json FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND run_id=?2 AND type='run_interrupt_result'",
            [ids.thread.as_str(), ids.run.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(result.0, "interrupted");
    let payload: Value = serde_json::from_str(&result.1).unwrap();
    assert_eq!(payload, settled[1].event.payload);
    let mut duplicate = IdAllocator::seeded(["wire-unissued-after-interrupted"]);
    assert!(
        settle_ordinary_root_interruption(
            &reopened,
            &ids.completion_scope(),
            &ids.provider,
            terminal,
            &ended_at,
            &mut duplicate,
        )
        .is_err()
    );
    assert_eq!(duplicate.issued(), 0);
}
