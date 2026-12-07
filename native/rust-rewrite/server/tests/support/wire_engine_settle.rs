//! Test-only bridge between authentic ACP adapter frames and durable ordinary
//! root settlement. No effect execution, checkpoint capture, or RPC occurs.

use std::time::Duration;

use rusqlite::params;
use serde_json::Value;
use t3_native_server::services::{
    orch_engine::{
        assistant_text_sqlite::persist_plain_assistant_text,
        event::StoredEvent,
        first_send_sqlite::FirstSendOutcome,
        ids::{EventId, IdAllocator, Timestamp},
        ingest::{
            PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope,
            normalize_assistant_text, normalize_completed_provider_turn,
            normalize_completed_root_terminal, normalize_running_provider_turn,
        },
        provider::AdapterEvent,
        provider_turn_sqlite::{
            persist_claimed_running_provider_turn, persist_completed_provider_turn,
        },
        run_completion_sqlite::settle_ordinary_root_completion,
        start_claim_delivery_sqlite::StartDeliveryClaim,
        store_read_sqlite::{decode_stored_event, read_command_events},
    },
    orchestration::{
        db::Store,
        events::{EventStore, ReadQuery},
    },
};
use tokio::{sync::broadcast, time::timeout};

use super::{
    wire_engine_peer::{NATIVE_SESSION, REPLY},
    wire_engine_start::{FixtureIds, StartedFixture, read_fixture_outcome},
};

pub struct CompletionReport {
    pub replayed_events: usize,
    pub reply: String,
}

pub(super) async fn next(frames: &mut broadcast::Receiver<AdapterEvent>) -> AdapterEvent {
    timeout(Duration::from_secs(2), frames.recv())
        .await
        .expect("bounded adapter frame timeout")
        .expect("adapter frame must not be lost")
}

pub(super) fn no_more(frames: &mut broadcast::Receiver<AdapterEvent>) {
    assert!(matches!(
        frames.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
}

fn pending() -> PendingNativeInputCounts {
    PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    }
}

fn scope(ids: &FixtureIds) -> ProviderTurnUpdateScope<'_> {
    ProviderTurnUpdateScope {
        attempt: &ids.attempt,
        ordinal: 1,
        native_turn_id: None,
        native_thread_id: Some(NATIVE_SESSION),
        pending: pending(),
    }
}

fn time(value: &Value, field: &str) -> Timestamp {
    Timestamp::new(value[field].as_str().expect("adapter timestamp"))
}

fn stamp(id: &str, occurred_at: &Timestamp) -> ProviderTurnEventStamp {
    ProviderTurnEventStamp {
        event_id: EventId::new(id),
        raw_event_id: None,
        occurred_at: occurred_at.clone(),
    }
}

/// The production outbox's public succeed helper checks only effect/owner,
/// so this disposable DB acknowledges using the stronger exact claim fence.
/// This is intentionally not a new runtime effect acknowledgment API.
fn acknowledge(f: &StartedFixture, generation: u32, at: &Timestamp) -> usize {
    f.db.connection()
        .execute(
            "UPDATE orchestration_v2_effect_outbox
            SET status='succeeded', lease_owner=NULL, completed_at=?1, updated_at=?1
          WHERE effect_id=?2 AND thread_id=?3
            AND effect_type='provider-turn.start' AND status='running'
            AND lease_owner=?4 AND lease_expires_at IS NULL
            AND typeof(attempt_count)='integer' AND attempt_count=?5
            AND completed_at IS NULL AND last_error IS NULL
            AND json_extract(payload_json,'$.type')='provider-turn.start'
            AND json_extract(payload_json,'$.runId')=?6 AND command_id=?7",
            params![
                at.as_str(),
                f.start_effect.as_str(),
                f.ids.thread.as_str(),
                f.worker_id,
                generation,
                f.ids.run.as_str(),
                f.send.command_id().as_str()
            ],
        )
        .unwrap()
}

pub(super) fn record_running(f: &StartedFixture, frame: &AdapterEvent) -> StoredEvent {
    let ids = &f.ids;
    assert_eq!(frame.kind.as_str(), "provider_turn.updated");
    let provider = frame.field("providerTurn").unwrap();
    assert_eq!(provider["status"], "running");
    assert_eq!(provider["id"], ids.provider_turn.as_str());
    assert_eq!(provider.get("nativeTurnRef"), Some(&Value::Null));
    assert_eq!(provider["nativeThreadRef"]["nativeId"], NATIVE_SESSION);
    let started_at = time(provider, "startedAt");
    let fact = normalize_running_provider_turn(
        ids.text_binding(),
        &ids.provider,
        frame,
        scope(ids),
        stamp("wire-running", &started_at),
    )
    .unwrap();
    let wrong = StartDeliveryClaim {
        effect: &f.start_effect,
        worker_id: f.worker_id,
        claim_attempt_count: f.claim_attempt_count + 1,
    };
    assert!(
        persist_claimed_running_provider_turn(
            &f.db,
            &wrong,
            &ids.start_target(),
            &ids.provider_turn,
            NATIVE_SESSION,
            &fact,
        )
        .is_err()
    );
    let exact = StartDeliveryClaim {
        claim_attempt_count: f.claim_attempt_count,
        ..wrong
    };
    let stored = persist_claimed_running_provider_turn(
        &f.db,
        &exact,
        &ids.start_target(),
        &ids.provider_turn,
        NATIVE_SESSION,
        &fact,
    )
    .unwrap();
    assert_eq!(acknowledge(f, f.claim_attempt_count + 1, &started_at), 0);
    assert_eq!(acknowledge(f, f.claim_attempt_count, &started_at), 1);
    stored
}

pub async fn settle_fixture(mut fixture: StartedFixture) -> CompletionReport {
    let running = next(&mut fixture.frames).await;
    let assistant = next(&mut fixture.frames).await;
    let completed = next(&mut fixture.frames).await;
    let terminal = next(&mut fixture.frames).await;
    no_more(&mut fixture.frames);
    let ids = &fixture.ids;

    assert_eq!(assistant.kind.as_str(), "message.updated");
    let message = assistant.field("message").unwrap();
    assert_eq!(message["text"], REPLY);
    assert_eq!(message["streaming"], false);
    assert_eq!(completed.kind.as_str(), "provider_turn.updated");
    let provider = completed.field("providerTurn").unwrap();
    assert_eq!(provider["status"], "completed");
    assert_eq!(provider.get("nativeTurnRef"), Some(&Value::Null));
    let ended_at = time(provider, "completedAt");
    let text = normalize_assistant_text(
        ids.text_binding(),
        &ids.provider,
        &assistant,
        EventId::new("wire-final-text"),
        None,
        ended_at.clone(),
    )
    .unwrap();
    let completed_fact = normalize_completed_provider_turn(
        ids.text_binding(),
        &ids.provider,
        &completed,
        scope(ids),
        stamp("wire-completed-provider-turn", &ended_at),
    )
    .unwrap();
    assert!(
        normalize_completed_root_terminal(
            ids.text_binding(),
            &ids.provider,
            &terminal,
            1,
            pending(),
        )
        .unwrap()
        .is_empty()
    );

    let running_stored = record_running(&fixture, &running);
    let text_stored = persist_plain_assistant_text(
        &fixture.db,
        &ids.text_binding(),
        &ids.attempt,
        std::slice::from_ref(&text),
    )
    .unwrap();
    let provider_stored = persist_completed_provider_turn(
        &fixture.db,
        &ids.text_binding(),
        &ids.attempt,
        &completed_fact,
    )
    .unwrap();
    let settled = settle_ordinary_root_completion(
        &fixture.db,
        &ids.completion_scope(),
        &ids.provider,
        &terminal,
        &ended_at,
        &mut IdAllocator::seeded([
            "wire-run-completed",
            "wire-node-completed",
            "wire-thread-idle",
            "wire-attempt-completed",
        ]),
    )
    .unwrap();
    assert_eq!(settled.len(), 4);
    let mut duplicate_ids = IdAllocator::seeded(["wire-not-issued"]);
    assert!(
        settle_ordinary_root_completion(
            &fixture.db,
            &ids.completion_scope(),
            &ids.provider,
            &terminal,
            &ended_at,
            &mut duplicate_ids,
        )
        .is_err()
    );
    assert_eq!(duplicate_ids.issued(), 0);
    // Fresh connection to the same on-disk DB, independent of the writer.
    let reopened = Store::open(fixture.dir.path()).unwrap();
    assert_eq!(
        read_fixture_outcome(&reopened, &fixture).unwrap(),
        Some(FirstSendOutcome::Completed {
            reply: REPLY.to_owned(),
            completed_at: ended_at.as_str().to_owned(),
        })
    );
    assert_eq!(
        read_command_events(&EventStore::new(&reopened), fixture.send.command_id()).unwrap(),
        fixture.intake.stored_events
    );
    let expected: Vec<_> = fixture
        .intake
        .stored_events
        .into_iter()
        .chain(fixture.startup)
        .chain([running_stored])
        .chain(text_stored)
        .chain([provider_stored])
        .chain(settled)
        .collect();
    let replay = EventStore::new(&reopened)
        .read_agent_events(&ReadQuery {
            thread_id: Some(ids.thread.as_str().to_owned()),
            limit: Some(32),
            ..ReadQuery::default()
        })
        .unwrap()
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(replay, expected);

    let message_row: String = reopened
        .connection()
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_messages
          WHERE thread_id=?1 AND message_id=?2",
            (ids.thread.as_str(), message["id"].as_str().unwrap()),
            |row| row.get(0),
        )
        .unwrap();
    let message_row: Value = serde_json::from_str(&message_row).unwrap();
    assert_eq!(message_row, text.payload);
    let (state, generation): (String, u32) = reopened
        .connection()
        .query_row(
            "SELECT status,attempt_count FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
            [fixture.start_effect.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "succeeded");
    assert_eq!(generation, fixture.claim_attempt_count);
    let count: i64 = reopened
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_checkpoints",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    CompletionReport {
        replayed_events: replay.len(),
        reply: message_row["text"].as_str().unwrap().to_owned(),
    }
}

pub async fn assert_refused_fixture(mut fixture: StartedFixture) {
    let before = EventStore::new(&fixture.db)
        .latest_agent_sequence(Some(fixture.ids.thread.as_str()))
        .unwrap();
    let running = next(&mut fixture.frames).await;
    assert_eq!(running.kind.as_str(), "provider_turn.updated");
    assert_eq!(running.field("providerTurn").unwrap()["status"], "running");
    let failure = next(&mut fixture.frames).await;
    assert_eq!(failure.kind.as_str(), "turn.terminal");
    assert_eq!(
        failure.field("status"),
        Some(&Value::String("failed".into()))
    );
    no_more(&mut fixture.frames);

    let mut ids = IdAllocator::seeded(["wire-malformed-not-issued"]);
    assert!(
        settle_ordinary_root_completion(
            &fixture.db,
            &fixture.ids.completion_scope(),
            &fixture.ids.provider,
            &failure,
            &time(running.field("providerTurn").unwrap(), "startedAt"),
            &mut ids,
        )
        .is_err()
    );
    assert_eq!(ids.issued(), 0);
    assert_eq!(
        EventStore::new(&fixture.db)
            .latest_agent_sequence(Some(fixture.ids.thread.as_str()))
            .unwrap(),
        before
    );
    let assistant_count: i64 = fixture
        .db
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_messages
          WHERE thread_id=?1 AND json_extract(payload_json,'$.role')='assistant'",
            [fixture.ids.thread.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(assistant_count, 0);
    let reopened = Store::open(fixture.dir.path()).unwrap();
    assert_eq!(
        read_fixture_outcome(&reopened, &fixture).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
}
