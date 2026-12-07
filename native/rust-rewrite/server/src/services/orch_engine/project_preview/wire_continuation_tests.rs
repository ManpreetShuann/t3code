//! Disposable ACP wire continuation admission, delivery and settlement.
//! Never exposes a second turn to HTTP callers.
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

/// Read the exact claim's durable acknowledgement and the correlated
/// nonterminal second-turn projection on one SQLite statement.
fn assert_second_start_only(
    store: &PreviewStore,
    second: &PreviewSend,
    provider_turn: &ProviderTurnId,
) {
    let target = second.target();
    let effect = second.effect_id();
    let bound: bool = store
        .db
        .connection()
        .query_row(
            "SELECT EXISTS(
               SELECT 1
               FROM orchestration_v2_effect_outbox e
               JOIN orchestration_v2_projection_runs r ON r.thread_id=e.thread_id
               JOIN orchestration_v2_projection_provider_turns t
                 ON t.thread_id=r.thread_id AND t.provider_thread_id=r.provider_thread_id
               WHERE e.effect_id=?1 AND e.command_id=?2 AND e.thread_id=?3
                 AND e.effect_type='provider-turn.start' AND e.status='succeeded'
                 AND e.attempt_count=1 AND e.completed_at IS NOT NULL
                 AND e.lease_owner IS NULL AND e.lease_expires_at IS NULL AND e.last_error IS NULL
                 AND r.run_id=?4 AND r.ordinal=2 AND r.status='running' AND r.completed_at IS NULL
                 AND t.provider_turn_id=?5 AND t.run_attempt_id=?6 AND t.node_id=?7
                 AND t.provider_thread_id=?8 AND t.ordinal=2 AND t.status='running'
                 AND t.started_at IS NOT NULL AND t.completed_at IS NULL
                 AND json_type(t.payload_json,'$.nativeTurnRef')='null'
                 AND json_extract(t.payload_json,'$.nativeThreadRef.nativeId')=?9
                 AND json_extract(t.payload_json,'$.nativeThreadRef.strength')='strong'
                 AND NOT EXISTS(
                   SELECT 1 FROM orchestration_v2_projection_messages m
                   WHERE m.thread_id=r.thread_id AND m.run_id=r.run_id AND m.role='assistant'
                 )
             )",
            rusqlite::params![
                effect.as_str(),
                second.command_id().as_str(),
                second.thread_id().as_str(),
                target.run.as_str(),
                provider_turn.as_str(),
                target.attempt.as_str(),
                target.root.as_str(),
                target.provider_thread.as_str(),
                second.wire_native_session_id(),
            ],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        bound,
        "the exact Start is acknowledged without terminal settlement"
    );
}

async fn verify_same_session_start_delivery(finish: PreviewFinish) {
    use crate::preview_wire_peer::{PreviewPromptLimit, WIRE_PREVIEW_REPLY};
    use tokio::sync::broadcast::error::TryRecvError;

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "First prompt").unwrap();
    let second = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "Second prompt").unwrap();
    let mut store = PreviewStore::new().unwrap();
    let mut active = wire_start::start_with_limit(&store, &first, PreviewPromptLimit::Two)
        .await
        .unwrap();
    let running = counts(&store);
    assert!(wire_continue_start::require_reusable(&store, &first, &second, &active).is_err());
    assert_eq!(counts(&store), running);

    let settled = match finish {
        PreviewFinish::Complete => wire_finish::complete(&store, &first, &mut active)
            .await
            .unwrap(),
        PreviewFinish::Stop => wire_finish::stop(&store, &first, &mut active)
            .await
            .unwrap(),
    };
    match finish {
        PreviewFinish::Complete => assert!(matches!(&settled, FirstSendOutcome::Completed { .. })),
        PreviewFinish::Stop => assert_eq!(settled, FirstSendOutcome::Interrupted),
    }

    let baseline = counts(&store);
    let wrong_scope = PreviewSend::new_wire(
        Uuid::new_v4(),
        thread,
        Uuid::new_v4(),
        "Wrong project prompt",
    )
    .unwrap();
    let other_store = PreviewStore::new().unwrap();
    assert!(wire_continue_start::require_reusable(&store, &first, &wrong_scope, &active).is_err());
    assert!(wire_continue_start::require_reusable(&other_store, &first, &second, &active).is_err());
    assert_eq!(counts(&store), baseline);

    let session = Arc::clone(&active.session);
    let prior_turn = active.provider_turn.clone();
    let native_session = active.native_session.clone();
    let mut continued = wire_continue_start::start_next(&store, &first, &second, active)
        .await
        .unwrap();
    assert!(
        Arc::ptr_eq(&continued.session, &session),
        "must reuse the live owner"
    );
    assert_eq!(
        continued.session.provider_session()["id"],
        first.provider_session.as_str()
    );
    assert_eq!(continued.native_session, native_session);
    assert_eq!(&continued.command, second.command_id());
    assert_ne!(continued.provider_turn, prior_turn);
    assert_eq!(
        continued.provider_turn.as_str(),
        format!("acp-text-turn:{}:2", second.target().attempt)
    );
    assert_second_start_only(&store, &second, &continued.provider_turn);

    // Observe the reply and successful end of the actual same-session wire
    // prompt, then verify those observations have not yet modified SQLite.
    let [message, provider, terminal] = tokio::time::timeout(GENERATED_TURN_TIMEOUT, async {
        [
            continued.frames.recv().await.unwrap(),
            continued.frames.recv().await.unwrap(),
            continued.frames.recv().await.unwrap(),
        ]
    })
    .await
    .expect("second prompt reaches the existing peer");
    let turn = continued.provider_turn.as_str();
    assert_eq!(message.kind.as_str(), "message.updated");
    let reply = message.field("message").unwrap();
    assert_eq!(reply["id"], format!("acp-text-reply:{turn}"));
    assert_eq!(reply["runId"], second.target().run.as_str());
    assert_eq!(reply["text"], WIRE_PREVIEW_REPLY);
    assert_eq!(reply["streaming"], false);

    assert_eq!(provider.kind.as_str(), "provider_turn.updated");
    let observed = provider.field("providerTurn").unwrap();
    assert_eq!(observed["id"], turn);
    assert_eq!(observed["ordinal"], 2);
    assert_eq!(observed["status"], "completed");
    assert_eq!(observed.get("nativeTurnRef"), Some(&Value::Null));
    assert_eq!(
        observed["nativeThreadRef"],
        json!({"driver":"acp","nativeId":native_session,"strength":"strong"})
    );
    assert_eq!(terminal.kind.as_str(), "turn.terminal");
    assert_eq!(terminal.str_field("providerTurnId"), Some(turn));
    assert_eq!(terminal.field("runOrdinal"), Some(&json!(2)));
    assert_eq!(terminal.str_field("status"), Some("completed"));
    assert!(matches!(
        continued.frames.try_recv(),
        Err(TryRecvError::Empty)
    ));

    let replay = admit(&store, project, &first, 1, &second).unwrap();
    assert!(!replay.result.committed);
    assert!(replay.cancelled_effect_ids.is_empty());
    assert_eq!(store.outcome(&first).unwrap().as_ref(), Some(&settled));
    assert_second_start_only(&store, &second, &continued.provider_turn);
    let provider_turn = continued.provider_turn.clone();
    drop(continued);
    drop(session);
    store.reopen().unwrap();
    assert_eq!(store.outcome(&first).unwrap().as_ref(), Some(&settled));
    assert_second_start_only(&store, &second, &provider_turn);
}

#[tokio::test]
async fn wire_claimed_second_start_reuses_session_after_completion() {
    verify_same_session_start_delivery(PreviewFinish::Complete).await;
}

#[tokio::test]
async fn wire_claimed_second_start_reuses_session_after_confirmed_stop() {
    verify_same_session_start_delivery(PreviewFinish::Stop).await;
}

#[tokio::test]
async fn reopened_attempted_wire_continuation_never_claims_or_delivers_again() {
    use super::continuation_history::WireHistorySecond;
    use crate::{
        acp_transport::ProtocolGeneration,
        preview_wire_peer::{SecondPromptCancel, open_preview_peer_with_held_second},
        services::orch_engine::{effect::EffectStatus, outbox::Outbox},
    };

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
    let settled = wire_finish::complete(&store, &first, &mut active)
        .await
        .unwrap();
    assert!(matches!(&settled, FirstSendOutcome::Completed { .. }));
    let history = store.wire_history(&first, None, None).unwrap();
    assert_eq!(history.turns.len(), 1);

    wire_continue_start::admit_next(&store, &first, &second, &active)
        .await
        .unwrap();
    let prior_worker = "prior-test-continuation-worker";
    let effect = second.effect_id();
    let spent = store
        .outbox
        .claim_scoped_start(
            &ClaimRequest {
                worker_id: prior_worker.to_owned(),
                exclude_restart_continuations: true,
                ..Default::default()
            },
            &effect,
            second.command_id(),
            second.thread_id(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(spent.attempt_count, 1);
    // Requeue the previously claimed row without delivering anything. A
    // recovered pending status is not evidence the prior worker did likewise.
    assert!(
        store
            .outbox
            .retry(&effect, prior_worker, "previous delivery unconfirmed", 0)
            .await
            .unwrap()
    );
    store.reopen().unwrap();
    wire_continue_start::require_reusable(&store, &first, &second, &active).unwrap();
    let pending = store.outbox.get(&effect).await.unwrap().unwrap();
    assert_eq!(pending.status, EffectStatus::Pending);
    assert_eq!(pending.attempt_count, 1);
    assert_eq!(pending.lease_owner, None);
    assert_eq!(
        wire_continue_finish::outcome(&store, &first, &second).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
    let before = counts(&store);
    assert!(matches!(
        wire_continue_start::deliver_admitted_next(&store, &first, &second, active).await,
        Err(PreviewError::State)
    ));
    // The rejected delivery drops its retained transport. The fixture's
    // watch closes without a second prompt, regardless of scheduler timing.
    assert!(held.wait_started().await.is_err());

    assert_eq!(store.outbox.get(&effect).await.unwrap(), Some(pending));
    assert_eq!(counts(&store), before);
    assert_eq!(store.outcome(&first).unwrap().as_ref(), Some(&settled));
    assert_eq!(
        wire_continue_finish::outcome(&store, &first, &second).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
    assert_eq!(
        store
            .wire_history(&first, Some(WireHistorySecond::Admitted(&second)), None)
            .unwrap(),
        history
    );
}

fn assert_completed_reply_rows(
    store: &PreviewStore,
    first: &PreviewSend,
    first_provider_turn: &ProviderTurnId,
    second: &PreviewSend,
    second_provider_turn: &ProviderTurnId,
    finish: PreviewFinish,
) {
    use crate::preview_wire_peer::WIRE_PREVIEW_REPLY;

    let conn = store.db.connection();
    let mut statement = conn
        .prepare(
            "SELECT r.ordinal, m.run_id, m.message_id, m.payload_json
                FROM orchestration_v2_projection_messages m
                JOIN orchestration_v2_projection_runs r
                  ON r.thread_id=m.thread_id AND r.run_id=m.run_id
                WHERE m.thread_id=?1 AND m.role='assistant' AND m.streaming=0
                  AND r.status='completed'
                ORDER BY r.ordinal, m.message_id",
        )
        .unwrap();
    let rows: Vec<(u64, String, String, String)> = statement
        .query_map([first.thread_id().as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let expected: Vec<_> = [
        (1, first, first_provider_turn),
        (2, second, second_provider_turn),
    ]
    .into_iter()
    .filter(|(ordinal, _, _)| *ordinal == 2 || finish == PreviewFinish::Complete)
    .collect();
    assert_eq!(rows.len(), expected.len());
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM orchestration_v2_projection_messages
             WHERE thread_id=?1 AND role='assistant'",
            [first.thread_id().as_str()],
            |row| row.get::<_, usize>(0)
        )
        .unwrap(),
        expected.len(),
        "no partial or interrupted assistant rows may leak"
    );
    for ((ordinal, run, id, raw), (expected_ordinal, send, provider_turn)) in
        rows.iter().zip(expected)
    {
        let payload: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(*ordinal, expected_ordinal);
        assert_eq!(run, send.target().run.as_str());
        assert_eq!(id, &format!("acp-text-reply:{provider_turn}"));
        assert_eq!(payload["text"], WIRE_PREVIEW_REPLY);
        assert_eq!(payload["streaming"], false);
    }
}

async fn verify_durable_wire_completion(finish: PreviewFinish) {
    use crate::preview_wire_peer::{PreviewPromptLimit, WIRE_PREVIEW_REPLY};

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let second_command = Uuid::new_v4();
    let first = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "First prompt").unwrap();
    let second = PreviewSend::new_wire(project, thread, second_command, "Second prompt").unwrap();
    let changed =
        PreviewSend::new_wire(project, thread, second_command, "Altered second prompt").unwrap();
    let never = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "Never sent").unwrap();
    let mut store = PreviewStore::new().unwrap();
    let mut active = wire_start::start_with_limit(&store, &first, PreviewPromptLimit::Two)
        .await
        .unwrap();
    let first_outcome = match finish {
        PreviewFinish::Complete => wire_finish::complete(&store, &first, &mut active)
            .await
            .unwrap(),
        PreviewFinish::Stop => wire_finish::stop(&store, &first, &mut active)
            .await
            .unwrap(),
    };
    match finish {
        PreviewFinish::Complete => {
            assert!(matches!(&first_outcome, FirstSendOutcome::Completed { .. }));
        }
        PreviewFinish::Stop => assert_eq!(first_outcome, FirstSendOutcome::Interrupted),
    }
    let session = Arc::clone(&active.session);
    let first_turn = active.provider_turn.clone();
    let mut continued = wire_continue_start::start_next(&store, &first, &second, active)
        .await
        .unwrap();
    assert!(Arc::ptr_eq(&continued.session, &session));
    let second_turn = continued.provider_turn.clone();
    assert_ne!(first_turn, second_turn);
    assert_eq!(
        wire_continue_finish::outcome(&store, &first, &second).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
    let pending = counts(&store);
    assert!(
        wire_continue_finish::complete_next(&store, &first, &changed, &mut continued)
            .await
            .is_err()
    );
    assert_eq!(counts(&store), pending);
    assert_second_start_only(&store, &second, &second_turn);

    let completed = wire_continue_finish::complete_next(&store, &first, &second, &mut continued)
        .await
        .unwrap();
    assert!(matches!(
        &completed,
        FirstSendOutcome::Completed { reply, completed_at }
            if reply == WIRE_PREVIEW_REPLY && !completed_at.is_empty()
    ));
    let final_counts = counts(&store);
    drop(continued);
    drop(session);

    for reopen in [false, true] {
        if reopen {
            store.reopen().unwrap();
        }
        assert_eq!(
            store.outcome(&first).unwrap().as_ref(),
            Some(&first_outcome)
        );
        assert_eq!(
            wire_continue_finish::outcome(&store, &first, &second)
                .unwrap()
                .as_ref(),
            Some(&completed)
        );
        assert!(wire_continue_finish::outcome(&store, &first, &changed).is_err());
        assert!(!matches!(
            wire_continue_finish::outcome(&store, &first, &never),
            Ok(Some(_))
        ));
        let replay = admit(&store, project, &first, 1, &second).unwrap();
        assert!(!replay.result.committed);
        assert!(replay.cancelled_effect_ids.is_empty());
        assert!(admit(&store, project, &first, 1, &changed).is_err());
        assert_completed_reply_rows(&store, &first, &first_turn, &second, &second_turn, finish);
        assert_eq!(counts(&store), final_counts);
    }
}

#[tokio::test]
async fn wire_second_completion_is_durable_after_completed_predecessor() {
    verify_durable_wire_completion(PreviewFinish::Complete).await;
}

#[tokio::test]
async fn wire_second_completion_is_durable_after_interrupted_predecessor() {
    verify_durable_wire_completion(PreviewFinish::Stop).await;
}

#[tokio::test]
async fn wire_second_completion_rolls_back_on_late_run_projection_failure() {
    use crate::preview_wire_peer::PreviewPromptLimit;
    use crate::services::orch_engine::{
        effect::EffectStatus,
        outbox::{ClaimRequest, Outbox},
    };

    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let first = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "First prompt").unwrap();
    let second = PreviewSend::new_wire(project, thread, Uuid::new_v4(), "Second prompt").unwrap();
    let mut store = PreviewStore::new().unwrap();
    let mut active = wire_start::start_with_limit(&store, &first, PreviewPromptLimit::Two)
        .await
        .unwrap();
    let first_outcome = wire_finish::complete(&store, &first, &mut active)
        .await
        .unwrap();
    assert!(matches!(&first_outcome, FirstSendOutcome::Completed { .. }));
    let mut continued = wire_continue_start::start_next(&store, &first, &second, active)
        .await
        .unwrap();
    let turn = continued.provider_turn.clone();
    assert_second_start_only(&store, &second, &turn);

    // These names are literal and the TEMP trigger is isolated on the owned
    // connection. A condition limits it to this test's exact second run.
    let conn = store.db.connection();
    conn.execute_batch(
        "CREATE TEMP TABLE reject_wire_completion_scope (run_id TEXT PRIMARY KEY);
         CREATE TEMP TRIGGER reject_wire_second_run_completion
          BEFORE UPDATE OF status ON main.orchestration_v2_projection_runs
          WHEN NEW.status='completed'
            AND NEW.run_id IN (SELECT run_id FROM reject_wire_completion_scope)
          BEGIN SELECT RAISE(ABORT,'synthetic second root write failure'); END;",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO reject_wire_completion_scope VALUES (?1)",
        [second.target().run.as_str()],
    )
    .unwrap();

    let before = counts(&store);
    let changes_before = conn.total_changes();
    assert!(
        wire_continue_finish::complete_next(&store, &first, &second, &mut continued)
            .await
            .is_err()
    );
    assert!(
        conn.total_changes() > changes_before,
        "failure must follow attempted SQLite writes, not reject the wire suffix before settlement"
    );
    assert_eq!(counts(&store), before);
    assert!(
        conn.is_autocommit(),
        "failed settlement must release its transaction"
    );
    assert_second_start_only(&store, &second, &turn);

    let checkpoint = format!("effect:checkpoint.capture:{}", second.target().run);
    let assert_no_checkpoint = |store: &PreviewStore| {
        assert_eq!(
            store
                .db
                .connection()
                .query_row(
                    "SELECT COUNT(*) FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
                    [checkpoint.as_str()],
                    |row| row.get::<_, usize>(0)
                )
                .unwrap(),
            0
        );
    };
    assert_no_checkpoint(&store);
    drop(continued);
    store.reopen().unwrap();
    // The private fixture now has no live delivery/settlement owner. The
    // second Start settled local admission before the failed root commit.
    // Reconciliation must not manufacture a durable outcome or retry it.
    let effect = second.effect_id();
    let admitted = store.outbox.get(&effect).await.unwrap().unwrap();
    assert_eq!(admitted.status, EffectStatus::Succeeded);
    assert_eq!(admitted.attempt_count, 1);
    store.outbox.reconcile_after_process_loss().await.unwrap();
    assert_eq!(store.outbox.get(&effect).await.unwrap(), Some(admitted));
    assert!(
        store
            .outbox
            .claim_fresh_scoped_start(
                &ClaimRequest {
                    worker_id: "test-new-process".into(),
                    ..ClaimRequest::default()
                },
                &effect,
                second.command_id(),
                second.thread_id(),
                second.target().run,
            )
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(counts(&store), before);
    assert_second_start_only(&store, &second, &turn);
    assert_no_checkpoint(&store);
    assert_eq!(
        wire_continue_finish::outcome(&store, &first, &second).unwrap(),
        Some(FirstSendOutcome::Pending)
    );
    assert_eq!(
        store.outcome(&first).unwrap().as_ref(),
        Some(&first_outcome)
    );
}
