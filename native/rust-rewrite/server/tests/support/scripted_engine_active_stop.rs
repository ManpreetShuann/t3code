//! A generated Stop request against the exact provider turn opened by Send.
//! An acknowledged interrupt effect is not a terminal provider observation;
//! the fixture separately feeds generated observations and leaves app settlement out.

use serde_json::{Value, json};
use t3_native_server::services::{
    orch_engine::{
        active_interrupt_ack_sqlite::acknowledge_claimed_active_interrupt,
        active_interrupt_claim_sqlite::{InterruptDeliveryClaim, require_claimed_active_interrupt},
        command::ServerCommand,
        command_replay_sqlite::read_early_thread_replay,
        decide_run::stop::{ActiveInterrupt, plan_active_interrupt},
        decider::{DecideInput, RuntimePolicy},
        effect::EffectStatus,
        ids::{
            EventId, IdAllocator, ProviderSessionId, ProviderThreadId, ProviderTurnId, RawEventId,
            Timestamp,
        },
        ingest::{
            PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope,
            normalize_interrupted_provider_turn, normalize_interrupted_root_terminal,
        },
        outbox::{ClaimRequest, Outbox},
        outbox_sqlite::SqliteOutbox,
        project_active_interrupt_sqlite::project_active_interrupt_request,
        provider::{AdapterEvent, ProviderAdapter},
        provider_turn_sqlite::persist_interrupted_provider_turn,
        store::CommitInput,
        store_read_sqlite::{decode_stored_event, read_command_events},
        store_sqlite::commit_single_thread,
        turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_interrupt},
    },
    orchestration::{
        db::{DATABASE_FILE, Store},
        events::{EventStore, ReadQuery},
    },
};

use crate::scripted_engine::start_fixture;

const STOP_TIME: &str = "2026-12-06T19:00:02.000Z";
const OBSERVATION_TIME: &str = "2026-12-06T19:00:03.000Z";
const WORKER: &str = "fixture-stop-worker";

fn outbox(path: &std::path::Path) -> SqliteOutbox {
    SqliteOutbox::with_clock(
        rusqlite::Connection::open(path.join(DATABASE_FILE)).unwrap(),
        || STOP_TIME.parse().unwrap(),
    )
}

fn statuses(db: &Store, thread_id: &str, run_id: &str, turn_id: &str) -> (String, String) {
    db.connection()
        .query_row(
            "SELECT r.status, t.status
             FROM orchestration_v2_projection_runs AS r
             CROSS JOIN orchestration_v2_projection_provider_turns AS t
             WHERE r.thread_id=?1 AND r.run_id=?2 AND t.thread_id=?1 AND t.provider_turn_id=?3",
            (thread_id, run_id, turn_id),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

pub async fn run() {
    let mut fixture = start_fixture(vec![]).await;
    let ids = &fixture.ids;
    let state = fixture.active_state();
    assert_eq!(fixture.calls.names(), ["open_session", "start_turn"]);
    let command = ServerCommand::decode_client(&json!({
        "type": "run.interrupt", "commandId": "fixture-active-stop",
        "threadId": ids.thread, "runId": ids.run,
    }))
    .unwrap();
    let mut live_session = fixture.session.provider_session().clone();
    // FakeSession's minimal live record omits this field.
    live_session["providerInstanceId"] = json!(fixture.adapter.instance_id());
    let capabilities = fixture.adapter.capabilities().await.unwrap();
    let supports_interrupt = capabilities["turns"]["supportsInterrupt"] == true;
    assert!(supports_interrupt);
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command: &command,
            now: Timestamp::new(STOP_TIME),
            ids: &mut IdAllocator::seeded(["fixture-active-stop-event"]),
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: live_session["id"].as_str().unwrap(),
            supports_interrupt,
            next_turn_item_ordinal: 2,
        },
    )
    .unwrap();
    assert_eq!((plan.events.len(), plan.effects.len()), (1, 1));
    let input = || CommitInput {
        command: &command,
        accepted_at: Timestamp::new(STOP_TIME),
        events: &plan.events,
        effects: &plan.effects,
        cancel_unsettled: plan.cancel_unsettled.as_ref(),
    };
    assert!(
        read_early_thread_replay(&fixture.db, &command)
            .unwrap()
            .is_none()
    );
    let binding = ids.text_binding();
    let committed = commit_single_thread(&fixture.db, input(), |tx, events| {
        project_active_interrupt_request(tx, &binding, &ids.attempt, events)
    })
    .unwrap();
    assert!(committed.result.committed);
    let [stored] = committed.result.stored_events.as_slice() else {
        panic!("Stop must commit one interrupt-request event");
    };
    let item = &stored.event.payload;

    let other_command = ServerCommand::decode_client(&json!({
        "type": "run.interrupt", "commandId": "fixture-second-active-stop",
        "threadId": ids.thread, "runId": ids.run,
    }))
    .unwrap();
    let other_plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command: &other_command,
            now: Timestamp::new(STOP_TIME),
            ids: &mut IdAllocator::seeded(["fixture-second-active-stop-event"]),
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: live_session["id"].as_str().unwrap(),
            supports_interrupt,
            next_turn_item_ordinal: 3,
        },
    )
    .unwrap();
    let other_result = commit_single_thread(
        &fixture.db,
        CommitInput {
            command: &other_command,
            accepted_at: Timestamp::new(STOP_TIME),
            events: &other_plan.events,
            effects: &other_plan.effects,
            cancel_unsettled: other_plan.cancel_unsettled.as_ref(),
        },
        |tx, events| project_active_interrupt_request(tx, &binding, &ids.attempt, events),
    );
    assert!(other_result.is_err());
    assert!(
        read_early_thread_replay(&fixture.db, &other_command)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        EventStore::new(&fixture.db)
            .latest_agent_sequence(Some(ids.thread.as_str()))
            .unwrap() as u64,
        committed.result.sequence
    );
    let out = outbox(fixture.dir.path());
    assert!(
        out.list_by_command_id(other_command.command_id())
            .await
            .unwrap()
            .is_empty()
    );
    let worker = ClaimRequest {
        worker_id: WORKER.into(),
        ..Default::default()
    };
    let lease = out.claim_next(&worker).await.unwrap().unwrap();
    assert_eq!(lease.id, plan.effects[0].id);
    assert_eq!(&lease.command_id, command.command_id());
    assert_eq!(lease.thread_id, ids.thread);
    assert_eq!(lease.status, EffectStatus::Running);
    assert_eq!(lease.lease_owner.as_deref(), Some(WORKER));
    assert_eq!(lease.attempt_count, 1);

    let claim = InterruptDeliveryClaim {
        effect: &lease.id,
        worker_id: WORKER,
        claim_attempt_count: lease.attempt_count,
    };
    let stale = InterruptDeliveryClaim {
        effect: &lease.id,
        worker_id: WORKER,
        claim_attempt_count: lease.attempt_count + 1,
    };
    let tx = fixture.db.connection().unchecked_transaction().unwrap();
    assert!(
        require_claimed_active_interrupt(&tx, &stale, &binding, &ids.attempt, &ids.session)
            .is_err()
    );
    require_claimed_active_interrupt(&tx, &claim, &binding, &ids.attempt, &ids.session).unwrap();
    tx.rollback().unwrap();
    assert_eq!(fixture.calls.names(), ["open_session", "start_turn"]);

    let request = lease.request.to_wire();
    assert_eq!(request["type"], "provider-turn.interrupt");
    let session = ProviderSessionId::new(request["providerSessionId"].as_str().unwrap());
    let provider_thread = ProviderThreadId::new(request["providerThreadId"].as_str().unwrap());
    let provider_turn = ProviderTurnId::new(request["providerTurnId"].as_str().unwrap());
    assert_eq!(session, ids.session);
    assert_eq!(provider_thread, ids.provider_thread);
    assert_eq!(provider_turn, ids.provider_turn);
    let interrupt = prepare_bound_interrupt(
        BoundInterrupt {
            thread: &lease.thread_id,
            provider_thread: &provider_thread,
            provider_turn: &provider_turn,
            session_id: &session,
            instance: &ids.provider,
            driver: "acp",
            attempt: &ids.attempt,
            root_node: &ids.root,
        },
        &fixture.adapter,
        InterruptRecords {
            app_thread: state.thread.as_ref().unwrap(),
            provider_thread: &state.provider_threads[0],
            provider_turn: &state.provider_turns[0],
            live_session: &live_session,
        },
    )
    .unwrap();
    assert_eq!(interrupt.rest["requestRuntimeRestart"], true);
    fixture.session.interrupt_turn(interrupt).await.unwrap();
    assert_eq!(
        fixture.calls.names(),
        ["open_session", "start_turn", "interrupt_turn"]
    );
    assert_eq!(
        fixture.calls.calls()[2].arguments["providerTurnId"],
        ids.provider_turn.as_str()
    );
    assert!(matches!(
        fixture.frames.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    let tx = fixture.db.connection().unchecked_transaction().unwrap();
    require_claimed_active_interrupt(&tx, &claim, &binding, &ids.attempt, &ids.session).unwrap();
    tx.rollback().unwrap();
    let now = Timestamp::new(STOP_TIME);
    assert!(
        acknowledge_claimed_active_interrupt(
            &fixture.db,
            &stale,
            &binding,
            &ids.attempt,
            &ids.session,
            &now,
        )
        .is_err()
    );
    assert!(
        acknowledge_claimed_active_interrupt(
            &fixture.db,
            &claim,
            &binding,
            &ids.attempt,
            &ids.session,
            &Timestamp::new("2026-12-06T19:00:01.999Z"),
        )
        .is_err()
    );
    assert_eq!(
        out.get(&lease.id).await.unwrap().unwrap().status,
        EffectStatus::Running
    );
    acknowledge_claimed_active_interrupt(
        &fixture.db,
        &claim,
        &binding,
        &ids.attempt,
        &ids.session,
        &now,
    )
    .unwrap();

    let thread_id = ids.thread.clone();
    let turn_id = ids.provider_turn.clone();
    let run_id = ids.run.clone();
    assert_eq!(
        statuses(
            &fixture.db,
            thread_id.as_str(),
            run_id.as_str(),
            turn_id.as_str()
        ),
        ("running".into(), "running".into()),
    );
    assert_eq!(
        EventStore::new(&fixture.db)
            .latest_agent_sequence(Some(thread_id.as_str()))
            .unwrap() as u64,
        committed.result.sequence,
    );

    // FakeSession only logs interrupt delivery. Explicitly feed a generated
    // observation for the already persisted turn instead of claiming that
    // the effect acknowledgement or FakeSession itself produced one.
    let mut observed_turn = state.provider_turns[0].clone();
    observed_turn["status"] = json!("interrupted");
    observed_turn["completedAt"] = json!(OBSERVATION_TIME);
    let provider_update = AdapterEvent::decode(&json!({
        "type": "provider_turn.updated", "driver": "acp", "threadId": thread_id,
        "providerTurn": observed_turn,
    }))
    .unwrap();
    let counts = || PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    };
    let observation = normalize_interrupted_provider_turn(
        ids.text_binding(),
        &ids.provider,
        &provider_update,
        ProviderTurnUpdateScope {
            attempt: &ids.attempt,
            ordinal: 1,
            native_turn_id: Some("fixture-native-turn"),
            native_thread_id: Some("fixture-only"),
            pending: counts(),
        },
        ProviderTurnEventStamp {
            event_id: EventId::new("fixture-active-turn-interrupted"),
            raw_event_id: Some(RawEventId::new("fixture-raw-active-turn-interrupted")),
            occurred_at: Timestamp::new(OBSERVATION_TIME),
        },
    )
    .unwrap();
    assert_eq!(observation.payload, observed_turn);
    let provider_stored =
        persist_interrupted_provider_turn(&fixture.db, &binding, &ids.attempt, &observation)
            .unwrap();
    assert!(provider_stored.sequence > committed.result.sequence);
    assert!(provider_stored.command_id.is_none());

    // The distinct terminal notification with no pending native inputs is
    // valid evidence but emits no domain events; this fixture does not run
    // the separate root settlement stage.
    let terminal = AdapterEvent::decode(&json!({
        "type": "turn.terminal", "driver": "acp",
        "providerThreadId": provider_thread, "providerTurnId": provider_turn,
        "runOrdinal": 1, "status": "interrupted",
        "threadDisposition": "reusable", "failure": null,
    }))
    .unwrap();
    assert!(
        normalize_interrupted_root_terminal(
            ids.text_binding(),
            &ids.provider,
            &terminal,
            1,
            counts(),
        )
        .unwrap()
        .is_empty()
    );

    let dir_path = fixture.dir.path().to_path_buf();
    let calls = fixture.calls.clone();
    // Explicitly drop the original store/session to prove the disk state.
    let crate::scripted_engine::StartedFixture {
        db,
        session,
        dir,
        ids,
        ..
    } = fixture;
    drop((out, db, session));
    let reopened = Store::open(&dir_path).unwrap();
    let out = outbox(dir.path());
    assert_eq!(
        read_command_events(&EventStore::new(&reopened), command.command_id()).unwrap(),
        committed.result.stored_events
    );
    let replay = read_early_thread_replay(&reopened, &command)
        .unwrap()
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.sequence, committed.result.sequence);
    assert_eq!(replay.stored_events, committed.result.stored_events);
    let item_json: String = reopened
        .connection()
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND turn_item_id=?2 AND provider_turn_id=?3
             AND type='run_interrupt_request' AND status='completed' AND ordinal=2",
            (
                thread_id.as_str(),
                item["id"].as_str().unwrap(),
                turn_id.as_str(),
            ),
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(serde_json::from_str::<Value>(&item_json).unwrap(), *item);
    let ack = out.get(&lease.id).await.unwrap().unwrap();
    assert_eq!(ack.status, EffectStatus::Succeeded);
    assert_eq!(ack.attempt_count, 1);
    assert_eq!(ack.completed_at, Some(now.clone()));
    assert!(
        acknowledge_claimed_active_interrupt(
            &reopened,
            &claim,
            &ids.text_binding(),
            &ids.attempt,
            &ids.session,
            &now,
        )
        .is_err()
    );
    let recovery = out.reconcile_after_process_loss().await.unwrap();
    assert_eq!((recovery.requeued, recovery.cancelled), (0, 0));
    let duplicate = commit_single_thread(&reopened, input(), |_, _| {
        panic!("the duplicate must not project a second item")
    })
    .unwrap();
    assert!(!duplicate.result.committed);
    assert_eq!(duplicate.result.sequence, committed.result.sequence);
    assert_eq!(
        out.list_by_command_id(command.command_id())
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(out.claim_next(&worker).await.unwrap().is_none());

    // Only the explicit provider observation persisted after the Stop
    // command; neither delivery nor the empty terminal normalization settled the app run.
    let post_stop = EventStore::new(&reopened)
        .read_agent_events(&ReadQuery {
            after_sequence: i64::try_from(committed.result.sequence).unwrap(),
            thread_id: Some(thread_id.as_str().into()),
            limit: Some(2),
            ..ReadQuery::default()
        })
        .unwrap()
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(post_stop, [provider_stored]);
    assert_eq!(
        statuses(
            &reopened,
            thread_id.as_str(),
            run_id.as_str(),
            turn_id.as_str()
        ),
        ("running".into(), "interrupted".into()),
    );
    let (provider_completed_at, provider_json): (String, String) = reopened
        .connection()
        .query_row(
            "SELECT completed_at, payload_json FROM orchestration_v2_projection_provider_turns
             WHERE thread_id=?1 AND provider_turn_id=?2 AND run_attempt_id=?3",
            (thread_id.as_str(), turn_id.as_str(), ids.attempt.as_str()),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(provider_completed_at, OBSERVATION_TIME);
    assert_eq!(
        serde_json::from_str::<Value>(&provider_json).unwrap(),
        observed_turn
    );
    let completion: Option<String> = reopened
        .connection()
        .query_row(
            "SELECT completed_at FROM orchestration_v2_projection_runs WHERE run_id=?1",
            [run_id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(completion, None);
    let (checkpoints, checkpoint_effects): (i64, i64) = reopened
        .connection()
        .query_row(
            "SELECT
                (SELECT COUNT(*) FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1),
                (SELECT COUNT(*) FROM orchestration_v2_effect_outbox
                 WHERE thread_id=?1 AND effect_type='checkpoint.capture')",
            [thread_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((checkpoints, checkpoint_effects), (0, 0));
    assert_eq!(
        calls.names(),
        ["open_session", "start_turn", "interrupt_turn"]
    );
}
