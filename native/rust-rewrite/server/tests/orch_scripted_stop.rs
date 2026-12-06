//! Manually driven Stop fixture. The adapter, running state, and caller's
//! resolved live binding are synthetic. This does not start a worker, claim
//! an RPC, launch a provider, or model terminal event ingestion.

use serde_json::{Map, json};
use t3_native_server::services::{
    orch_engine::{
        command::ServerCommand,
        decide_run::stop::{ActiveInterrupt, plan_active_interrupt},
        decider::{DecideInput, RuntimePolicy},
        effect::EffectStatus,
        fake::FakeAdapter,
        ids::{
            IdAllocator, NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId,
            ProviderTurnId, RunAttemptId, Timestamp,
        },
        outbox::{ClaimRequest, Outbox},
        outbox_sqlite::SqliteOutbox,
        projector,
        provider::{OpenSessionInput, ProviderAdapter},
        state::ThreadState,
        store::CommitInput,
        store_read_sqlite::read_command_events,
        store_sqlite::commit_single_thread,
        turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_interrupt},
    },
    orchestration::{
        db::{DATABASE_FILE, Store},
        events::EventStore,
    },
};

const NOW: &str = "2026-12-06T19:00:00.000Z";

fn outbox(dir: &tempfile::TempDir) -> SqliteOutbox {
    SqliteOutbox::with_clock(
        rusqlite::Connection::open(dir.path().join(DATABASE_FILE)).unwrap(),
        || NOW.parse().unwrap(),
    )
}

async fn manually_drive_stop(acknowledge_before_reopen: bool) {
    let command = ServerCommand::decode_client(&json!({
        "type":"run.interrupt","commandId":"fixture-stop","threadId":"fixture-thread",
        "runId":"fixture-run"
    }))
    .unwrap();
    let thread = command.thread_id();
    let adapter = FakeAdapter::new("fixture-acp", "acp");
    let instance = ProviderInstanceId::new("fixture-acp");
    let session_id = ProviderSessionId::new("fixture-session");
    let root_node = NodeId::new("fixture-node");
    let attempt = RunAttemptId::new("fixture-attempt");
    let native_thread = json!({"driver":"acp","nativeId":"fixture-native","strength":"strong"});
    let state = ThreadState {
        thread: Some(json!({
            "id":thread,"archivedAt":null,"deletedAt":null,
            "activeProviderThreadId":"fixture-provider-thread","providerInstanceId":instance
        })),
        runs: vec![json!({
            "id":"fixture-run","status":"running","rootNodeId":root_node,
            "providerThreadId":"fixture-provider-thread","activeAttemptId":attempt,
            "providerInstanceId":instance,"userMessageId":"fixture-message"
        })],
        nodes: vec![json!({"id":root_node})],
        provider_threads: vec![json!({
            "id":"fixture-provider-thread","appThreadId":thread,"providerInstanceId":instance,
            "providerSessionId":session_id,"driver":"acp","status":"active","ownerNodeId":root_node,
            "nativeThreadRef":native_thread,"pendingBackgroundTasks":[]
        })],
        provider_turns: vec![json!({
            "id":"fixture-provider-turn","providerThreadId":"fixture-provider-thread",
            "runAttemptId":attempt,"nodeId":root_node,"status":"running",
            "startedAt":NOW,"completedAt":null,"nativeThreadRef":native_thread,
            "nativeTurnRef":{"driver":"acp","nativeId":"fixture-native-turn","strength":"strong"}
        })],
        ..ThreadState::default()
    };
    let calls = adapter.calls();
    let session = adapter
        .open_session(OpenSessionInput {
            thread_id: thread.clone(),
            provider_session_id: session_id.clone(),
            model_selection: Map::new(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        })
        .await
        .unwrap();
    // FakeSession's minimal record omits the instance. Supply the identity
    // of the exact fake adapter that just resolved it, as its real contract does.
    let mut live_session = session.provider_session().clone();
    live_session["providerInstanceId"] = json!(adapter.instance_id());
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command: &command,
            now: Timestamp::new(NOW),
            ids: &mut IdAllocator::seeded(["fixture-stop-event"]),
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: live_session["id"].as_str().unwrap(),
            supports_interrupt: true,
            next_turn_item_ordinal: 1,
        },
    )
    .unwrap();
    assert_eq!((plan.events.len(), plan.effects.len()), (1, 1));
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path()).unwrap();
    let input = || CommitInput {
        command: &command,
        accepted_at: Timestamp::new(NOW),
        events: &plan.events,
        effects: &plan.effects,
        cancel_unsettled: plan.cancel_unsettled.as_ref(),
    };
    let committed = commit_single_thread(&db, input(), |_, events| {
        // No SQL turn-item writer is claimed by this fixture. Inspect the
        // actual persisted event batch with the production fold.
        let folded = projector::fold(events.to_vec());
        assert_eq!(folded.turn_items.len(), 1);
        assert_eq!(folded.turn_items[0]["type"], "run_interrupt_request");
        Ok(())
    })
    .unwrap();
    assert!(committed.result.committed);
    assert_eq!(calls.names(), ["open_session"]);

    let owner = ClaimRequest {
        worker_id: "fixture-worker".into(),
        ..ClaimRequest::default()
    };
    let other = ClaimRequest {
        worker_id: "other-worker".into(),
        ..ClaimRequest::default()
    };
    let out = outbox(&dir);
    let lease = out.claim_next(&owner).await.unwrap().unwrap();
    assert_eq!(lease.status, EffectStatus::Running);
    assert_eq!(lease.id, plan.effects[0].id);
    assert_eq!(&lease.command_id, command.command_id());
    assert_eq!(&lease.thread_id, thread);
    assert_eq!(lease.lease_owner.as_deref(), Some(owner.worker_id.as_str()));
    assert!(out.claim_next(&other).await.unwrap().is_none());

    // Manual fixture dispatch uses the leased request, not the planner's
    // in-memory copy or a second caller-supplied turn target.
    let leased = lease.request.to_wire();
    assert_eq!(leased["type"], "provider-turn.interrupt");
    let leased_session = ProviderSessionId::new(leased["providerSessionId"].as_str().unwrap());
    let leased_thread = ProviderThreadId::new(leased["providerThreadId"].as_str().unwrap());
    let leased_turn = ProviderTurnId::new(leased["providerTurnId"].as_str().unwrap());
    let prepared = prepare_bound_interrupt(
        BoundInterrupt {
            thread: &lease.thread_id,
            provider_thread: &leased_thread,
            provider_turn: &leased_turn,
            session_id: &leased_session,
            instance: &instance,
            driver: "acp",
            attempt: &attempt,
            root_node: &root_node,
        },
        &adapter,
        InterruptRecords {
            app_thread: state.thread.as_ref().unwrap(),
            provider_thread: &state.provider_threads[0],
            provider_turn: &state.provider_turns[0],
            live_session: &live_session,
        },
    )
    .unwrap();
    assert_eq!(prepared.rest["requestRuntimeRestart"], true);
    session.interrupt_turn(prepared).await.unwrap();
    assert_eq!(calls.names(), ["open_session", "interrupt_turn"]);
    assert_eq!(
        calls.calls()[1].arguments["providerTurnId"],
        leased_turn.as_str()
    );

    if acknowledge_before_reopen {
        assert!(!out.succeed(&lease.id, &other.worker_id).await.unwrap());
        assert!(out.succeed(&lease.id, &owner.worker_id).await.unwrap());
    }
    drop(out);
    drop(db);
    drop(session);

    let db = Store::open(dir.path()).unwrap();
    let out = outbox(&dir);
    let recovery = out.reconcile_after_process_loss().await.unwrap();
    assert_eq!(recovery.requeued, 0);
    assert_eq!(recovery.cancelled, usize::from(!acknowledge_before_reopen));
    let settled = out.get(&lease.id).await.unwrap().unwrap();
    assert_eq!(
        settled.status,
        if acknowledge_before_reopen {
            EffectStatus::Succeeded
        } else {
            EffectStatus::Cancelled
        }
    );
    assert_eq!(settled.attempt_count, 1);
    let duplicate =
        commit_single_thread(&db, input(), |_, _| panic!("duplicate must not project")).unwrap();
    assert!(!duplicate.result.committed);
    assert_eq!(duplicate.result.sequence, committed.result.sequence);
    assert_eq!(
        out.list_by_command_id(command.command_id())
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(out.claim_next(&other).await.unwrap().is_none());
    let events = read_command_events(&EventStore::new(&db), command.command_id()).unwrap();
    assert_eq!(events, committed.result.stored_events);
    assert_eq!(calls.names(), ["open_session", "interrupt_turn"]);
}

#[tokio::test]
async fn acknowledged_scripted_stop_replays_without_another_provider_call() {
    manually_drive_stop(true).await;
}

#[tokio::test]
async fn process_loss_after_scripted_interrupt_does_not_requeue_the_lost_lease() {
    manually_drive_stop(false).await;
}
