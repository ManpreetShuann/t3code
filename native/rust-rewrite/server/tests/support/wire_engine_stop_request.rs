//! Commit and fence the ordinary first-turn Stop request for the duplex tests.
//! This helper deliberately does not send the request or acknowledge it.

use rusqlite::Transaction;
use serde_json::{Value, json};
use t3_native_server::{
    acp_provider_adapter::AcpProviderAdapter,
    services::{
        orch_engine::{
            active_interrupt_claim_sqlite::{
                InterruptDeliveryClaim, require_claimed_active_interrupt,
            },
            command::ServerCommand,
            decide_run::stop::{ActiveInterrupt, plan_active_interrupt},
            decider::{DecideInput, RuntimePolicy},
            effect::EffectStatus,
            event::StoredEvent,
            ids::{EffectId, IdAllocator, Timestamp},
            outbox::{ClaimRequest, Outbox},
            outbox_sqlite::SqliteOutbox,
            project_active_interrupt_sqlite::project_active_interrupt_request,
            projector,
            provider::{InterruptInput, ProviderAdapter},
            store::{CommitInput, ReceiptStatus},
            store_read_sqlite::{decode_stored_event, read_command_events, read_thread_receipt},
            store_sqlite::commit_single_thread,
            turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_acp_wire_interrupt},
        },
        orchestration::{
            db::{DATABASE_FILE, StoreError},
            events::{EventStore, ReadQuery},
        },
    },
};

use super::wire_engine_start::StartedFixture;

const WORKER: &str = "wire-engine-stop-worker";
const RUNNING_EVENTS: usize = 13;

pub struct StopRequest {
    pub command: ServerCommand,
    pub effect: EffectId,
    pub worker_id: &'static str,
    pub claim_attempt_count: u32,
    pub input: InterruptInput,
    pub occurred_at: Timestamp,
    pub stored: StoredEvent,
}

fn next_item(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<u64> {
    tx.query_row(
        "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM (
            SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items
                WHERE thread_id=?1
            UNION ALL
            SELECT MAX(ordinal) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
        )",
        [thread],
        |row| row.get(0),
    )
}

pub async fn request_stop(fixture: &StartedFixture, adapter: &AcpProviderAdapter) -> StopRequest {
    let ids = &fixture.ids;
    let db = &fixture.db;
    let thread = ids.thread.as_str();
    let supports_interrupt =
        adapter.capabilities().await.unwrap()["turns"]["supportsInterrupt"] == Value::Bool(true);
    let (state, ordinal) = {
        let tx = db.connection().unchecked_transaction().unwrap();
        let events = EventStore::new(db)
            .read_agent_events(&ReadQuery {
                thread_id: Some(thread.to_owned()),
                limit: Some(RUNNING_EVENTS as i64 + 1),
                ..ReadQuery::default()
            })
            .unwrap()
            .into_iter()
            .map(decode_stored_event)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(events.len(), RUNNING_EVENTS);
        let mut state = projector::fold(events);
        let app: String = tx
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                [thread],
                |row| row.get(0),
            )
            .unwrap();
        state.thread = Some(serde_json::from_str(&app).unwrap());
        let ordinal = next_item(&tx, thread).unwrap();
        assert_eq!(ordinal, 2);
        tx.rollback().unwrap();
        (state, ordinal)
    };
    let [provider_thread] = state.provider_threads.as_slice() else {
        panic!("expected exactly one active provider thread");
    };
    let [provider_turn] = state.provider_turns.as_slice() else {
        panic!("expected exactly one running provider turn");
    };
    let input = prepare_bound_acp_wire_interrupt(
        BoundInterrupt {
            thread: &ids.thread,
            provider_thread: &ids.provider_thread,
            provider_turn: &ids.provider_turn,
            session_id: &ids.session,
            instance: &ids.provider,
            driver: "acp",
            attempt: &ids.attempt,
            root_node: &ids.root,
        },
        adapter,
        InterruptRecords {
            app_thread: state.thread.as_ref().unwrap(),
            provider_thread,
            provider_turn,
            live_session: fixture._session.provider_session(),
        },
    )
    .unwrap();
    assert_eq!(input.provider_turn_id, ids.provider_turn);
    assert!(
        input.rest.is_empty(),
        "a wire Stop never restarts a runtime"
    );
    let command = ServerCommand::decode_client(&json!({
        "type":"run.interrupt","commandId":"wire-engine-stop","threadId":thread,"runId":ids.run,
    }))
    .unwrap();
    let occurred_at = Timestamp::new(
        jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
    );
    let mut allocator = IdAllocator::seeded(["wire-stop-requested"]);
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command: &command,
            now: occurred_at.clone(),
            ids: &mut allocator,
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: ids.session.as_str(),
            supports_interrupt,
            next_turn_item_ordinal: ordinal,
        },
    )
    .unwrap();
    let [pending] = plan.effects.as_slice() else {
        panic!("expected just one interrupt effect");
    };
    assert_eq!(
        pending.request.to_wire(),
        json!({"type":"provider-turn.interrupt","providerSessionId":ids.session,
            "providerThreadId":ids.provider_thread,"providerTurnId":ids.provider_turn})
    );
    let committed = commit_single_thread(
        db,
        CommitInput {
            command: &command,
            accepted_at: occurred_at.clone(),
            events: &plan.events,
            effects: &plan.effects,
            cancel_unsettled: plan.cancel_unsettled.as_ref(),
        },
        |tx, events| {
            if next_item(tx, thread)? != ordinal
                || events
                    .first()
                    .and_then(|event| event.event.payload["ordinal"].as_u64())
                    != Some(ordinal)
            {
                return Err(StoreError("wire Stop item ordering changed".into()));
            }
            project_active_interrupt_request(tx, &ids.text_binding(), &ids.attempt, events)
        },
    )
    .unwrap();
    assert!(committed.result.committed);
    let [stored]: [StoredEvent; 1] = committed.result.stored_events.try_into().unwrap();
    let receipt = read_thread_receipt(db, &ids.thread, command.command_id())
        .unwrap()
        .unwrap();
    assert_eq!(receipt.status, ReceiptStatus::Accepted);
    assert_eq!(receipt.command_type, "run.interrupt");
    assert_eq!(receipt.result_sequence, stored.sequence);
    assert_eq!(
        read_command_events(&EventStore::new(db), command.command_id()).unwrap(),
        std::slice::from_ref(&stored)
    );
    let outbox = SqliteOutbox::new(
        rusqlite::Connection::open(fixture.dir.path().join(DATABASE_FILE)).unwrap(),
    );
    let queued = outbox
        .list_by_command_id(command.command_id())
        .await
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, pending.id);
    assert_eq!(queued[0].status, EffectStatus::Pending);
    let lease = outbox
        .claim_scoped_interrupt(
            &ClaimRequest {
                worker_id: WORKER.into(),
                exclude_restart_continuations: true,
                ..Default::default()
            },
            &pending.id,
            command.command_id(),
            &ids.thread,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.id, pending.id);
    assert_eq!(&lease.command_id, command.command_id());
    assert_eq!(lease.thread_id, ids.thread);
    assert_eq!(lease.request, pending.request);
    assert_eq!(lease.status, EffectStatus::Running);
    assert_eq!(lease.lease_owner.as_deref(), Some(WORKER));
    assert_eq!(lease.attempt_count, 1);
    let wrong = InterruptDeliveryClaim {
        effect: &lease.id,
        worker_id: WORKER,
        claim_attempt_count: lease.attempt_count + 1,
    };
    let exact = InterruptDeliveryClaim {
        claim_attempt_count: lease.attempt_count,
        ..wrong
    };
    let tx = db.connection().unchecked_transaction().unwrap();
    assert!(
        require_claimed_active_interrupt(
            &tx,
            &wrong,
            &ids.text_binding(),
            &ids.attempt,
            &ids.session
        )
        .is_err()
    );
    require_claimed_active_interrupt(&tx, &exact, &ids.text_binding(), &ids.attempt, &ids.session)
        .unwrap();
    tx.rollback().unwrap();
    StopRequest {
        command,
        effect: lease.id,
        worker_id: WORKER,
        claim_attempt_count: lease.attempt_count,
        input,
        occurred_at,
        stored,
    }
}
