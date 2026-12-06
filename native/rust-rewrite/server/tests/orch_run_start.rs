use serde_json::{Map, Value, json};
use services::orch_engine::{
    event::DomainEvent,
    ids::{
        CheckpointScopeId, IdAllocator, NodeId, ProviderInstanceId, ProviderSessionId,
        ProviderThreadId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    run_start::{ResolvedRootStart, RootStartScope, plan_started_root_run},
    run_start_sqlite::{RunStartTarget, write_ordinary_root_start},
    state::ThreadState,
};
use services::orchestration::{
    db::Store,
    events::{EventStore, ReadQuery},
};
use t3_native_server::services;

const BEFORE: &str = "2026-12-06T19:00:00.000Z";
const NOW: &str = "2026-12-06T19:00:01.000Z";

struct Fixture {
    snapshot: ThreadState,
    session: Value,
    loaded: Value,
}

fn flags(names: &[&str]) -> Value {
    Value::Object(Map::from_iter(
        names.iter().map(|key| ((*key).into(), json!(false))),
    ))
}

fn capabilities() -> Value {
    let mut turns = flags(&[
        "exposesNativeTurnId",
        "emitsTurnStarted",
        "emitsTurnCompleted",
        "supportsInterrupt",
        "supportsActiveSteering",
        "supportsSteeringByInterruptRestart",
        "supportsQueuedMessages",
    ]);
    turns["terminalStatusQuality"] = json!("strong");
    let mut context = flags(&[
        "acceptsSystemContext",
        "acceptsDeveloperContext",
        "acceptsSyntheticUserContext",
        "canGenerateSummaries",
        "canConsumeHandoffSummaries",
        "supportsDeltaHandoff",
        "supportsFullThreadHandoff",
    ]);
    context["maxRecommendedHandoffChars"] = Value::Null;
    json!({
        "sessions":flags(&["supportsMultipleProviderThreadsPerSession","supportsModelSwitchInSession",
            "supportsProviderSwitchingViaHandoff","supportsRuntimeModeSwitchInSession","pendingRequestsSurviveRestart"]),
        "threads":flags(&["canCreateEmptyThread","canReadThreadSnapshot","canRollbackThread","canForkThread",
            "canForkFromTurn","canForkFromSubagentThread","exposesNativeThreadId"]),
        "turns":turns,
        "streaming":flags(&["streamsAssistantText","streamsReasoning","streamsToolOutput","streamsPlanText","emitsMessageCompleted"]),
        "tools":flags(&["exposesToolItemIds","emitsToolStarted","emitsToolCompleted","emitsToolOutput",
            "supportsMcpTools","supportsDynamicToolCallbacks"]),
        "approvals":flags(&["supportsCommandApproval","supportsFileReadApproval","supportsFileChangeApproval",
            "supportsApplyPatchApproval","approvalsHaveNativeRequestIds","approvalCallbacksAreLiveOnly","approvalsCanOriginateFromSubagents"]),
        "planning":flags(&["emitsPlanUpdated","emitsTodoList","emitsProposedPlan","supportsStructuredQuestions","planDeltasHaveItemIds"]),
        "subagents":flags(&["supportsSubagents","exposesSubagentThreadIds","emitsSubagentLifecycle",
            "canWaitForSubagents","canCloseSubagents","canForkSubagentThread"]),
        "context":context,
        "checkpointing":flags(&["appCanCheckpointFilesystem","supportsNestedCheckpointScopes",
            "providerCanRollbackConversation","providerRollbackReturnsSnapshot","providerCanReadConversationSnapshot"]),
        "identity":{"nativeThreadIds":"strong","nativeTurnIds":"none","nativeItemIds":"none","nativeRequestIds":"none"},
        "runtimePolicy":{"enforcement":"client-boundary"}
    })
}

fn fixture() -> Fixture {
    let placeholder = json!({
        "id":"provider-thread-1","appThreadId":"thread-1","driver":"acp","providerInstanceId":"acp-fixture",
        "providerSessionId":null,"ownerNodeId":null,"status":"not_loaded","nativeThreadRef":null,
        "nativeConversationHeadRef":null,"firstRunOrdinal":1,"lastRunOrdinal":1,
        "handoffIds":[],"forkedFrom":null,"pendingBackgroundTasks":[],"createdAt":BEFORE,"updatedAt":BEFORE
    });
    let mut loaded = placeholder.clone();
    loaded["nativeThreadRef"] =
        json!({"driver":"acp","nativeId":"fresh-native-thread","strength":"strong"});
    loaded["providerSessionId"] = json!("session-1");
    loaded["status"] = json!("idle");
    loaded["createdAt"] = json!(NOW);
    let snapshot = ThreadState {
        thread: Some(json!({
            "id":"thread-1","activeProviderThreadId":null,"providerInstanceId":"acp-fixture",
            "runtimeMode":"approval-required","interactionMode":"plan","archivedAt":null,"deletedAt":null,
            "forkedFrom":null,"lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"thread-1"}
        })),
        runs: vec![json!({
            "id":"run-1","threadId":"thread-1","ordinal":1,"providerInstanceId":"acp-fixture",
            "modelSelection":{"instanceId":"acp-fixture","model":"fixture-model"},"providerThreadId":"provider-thread-1",
            "userMessageId":"user-1","rootNodeId":"root-1","activeAttemptId":"attempt-1","status":"starting",
            "requestedAt":BEFORE,"startedAt":null,"completedAt":null,"checkpointId":null,"contextHandoffId":null,
            "queuePosition":null
        })],
        attempts: vec![json!({
            "id":"attempt-1","runId":"run-1","attemptOrdinal":1,"rootNodeId":"root-1",
            "providerInstanceId":"acp-fixture","providerThreadId":"provider-thread-1","providerTurnId":null,
            "reason":"initial","status":"pending","startedAt":null,"completedAt":null
        })],
        nodes: vec![json!({
            "id":"root-1","threadId":"thread-1","runId":"run-1","parentNodeId":null,"rootNodeId":"root-1",
            "kind":"root_turn","status":"pending","countsForRun":true,"providerThreadId":"provider-thread-1",
            "providerTurnId":null,"nativeItemRef":null,"runtimeRequestId":null,"checkpointScopeId":"scope-1",
            "startedAt":null,"completedAt":null
        })],
        messages: vec![json!({
            "id":"user-1","threadId":"thread-1","runId":"run-1","nodeId":"root-1","role":"user",
            "text":"A fixture prompt.","createdBy":"user","creationSource":"web",
            "attachments":[],"streaming":false,"createdAt":BEFORE,"updatedAt":BEFORE
        })],
        checkpoint_scopes: vec![json!({
            "id":"scope-1","threadId":"thread-1","runId":"run-1","nodeId":"root-1","parentScopeId":null,
            "providerThreadId":"provider-thread-1","kind":"root_run","ordinalWithinParent":0,"advancesAppRunCount":true,
            "cwd":"/not-executed","createdAt":BEFORE
        })],
        turn_items: vec![json!({
            "id":"turn-item:message:user-1","threadId":"thread-1","runId":"run-1","nodeId":"root-1",
            "providerThreadId":"provider-thread-1","providerTurnId":null,"nativeItemRef":null,"parentItemId":null,
            "ordinal":100,"status":"completed","title":null,"startedAt":BEFORE,"completedAt":BEFORE,"updatedAt":BEFORE,
            "type":"user_message","messageId":"user-1","inputIntent":"turn_start","text":"A fixture prompt.",
            "attachments":[],"createdBy":"user","creationSource":"web",
        })],
        provider_threads: vec![placeholder],
        ..ThreadState::default()
    };
    let session = json!({
        "id":"session-1","driver":"acp","providerInstanceId":"acp-fixture","status":"ready",
        "cwd":"/not-executed","model":null,"capabilities":capabilities(),"extensionStatuses":[],
        "createdAt":BEFORE,"updatedAt":NOW,"lastError":null
    });
    Fixture {
        snapshot,
        session,
        loaded,
    }
}

fn plan(fixture: &Fixture, ids: &mut IdAllocator) -> Result<[DomainEvent; 5], String> {
    plan_started_root_run(
        &fixture.snapshot,
        RootStartScope {
            thread: &ThreadId::new("thread-1"),
            run: &RunId::new("run-1"),
            attempt: &RunAttemptId::new("attempt-1"),
            root_node: &NodeId::new("root-1"),
            provider_thread: &ProviderThreadId::new("provider-thread-1"),
            provider_session: &ProviderSessionId::new("session-1"),
            checkpoint_scope: &CheckpointScopeId::new("scope-1"),
            instance: &ProviderInstanceId::new("acp-fixture"),
            driver: "acp",
            native_thread_id: "fresh-native-thread",
        },
        ResolvedRootStart {
            provider_session: &fixture.session,
            loaded_provider_thread: &fixture.loaded,
        },
        &Timestamp::new(NOW),
        ids,
    )
    .map_err(|err| err.0)
}

fn ids() -> IdAllocator {
    IdAllocator::seeded([
        "session-event",
        "provider-thread-event",
        "run-event",
        "attempt-event",
        "node-event",
    ])
}

#[test]
fn exact_original_start_event_order_envelopes_and_complete_records() {
    let fixture = fixture();
    let mut ids = ids();
    let batch = plan(&fixture, &mut ids).unwrap();
    assert_eq!(ids.issued(), 5);
    let [session, provider, run, attempt, node] = batch.map(|event| event.to_wire());

    let provider_envelope = |id, kind, payload: Value| {
        json!({
            "id":id,"type":kind,"threadId":"thread-1","driver":"acp","providerInstanceId":"acp-fixture",
            "occurredAt":NOW,"payload":payload
        })
    };
    let app_envelope = |id, kind, payload: Value| {
        json!({
            "id":id,"type":kind,"threadId":"thread-1","runId":"run-1","nodeId":"root-1",
            "providerInstanceId":"acp-fixture","occurredAt":NOW,"payload":payload
        })
    };
    assert_eq!(
        session,
        provider_envelope("session-event", "provider-session.updated", fixture.session)
    );
    let mut expected = fixture.loaded.clone();
    expected["contextUsage"] = Value::Null;
    expected["status"] = json!("active");
    expected["firstRunOrdinal"] = json!(1);
    expected["lastRunOrdinal"] = json!(1);
    expected["createdAt"] = json!(BEFORE);
    expected["updatedAt"] = json!(NOW);
    assert_eq!(
        provider,
        provider_envelope("provider-thread-event", "provider-thread.updated", expected)
    );
    let running = |mut payload: Value| {
        payload["status"] = json!("running");
        payload["startedAt"] = json!(NOW);
        payload
    };
    assert_eq!(
        run,
        app_envelope(
            "run-event",
            "run.updated",
            running(fixture.snapshot.runs[0].clone())
        )
    );
    let mut expected_attempt = running(fixture.snapshot.attempts[0].clone());
    expected_attempt["nativeThreadId"] = json!("fresh-native-thread");
    expected_attempt["startedModes"] =
        json!({"runtimeMode":"approval-required","interactionMode":"plan"});
    assert_eq!(
        attempt,
        app_envelope("attempt-event", "run-attempt.updated", expected_attempt)
    );
    assert_eq!(
        node,
        app_envelope(
            "node-event",
            "node.updated",
            running(fixture.snapshot.nodes[0].clone())
        )
    );

    assert_eq!(fixture.snapshot.runs[0]["status"], "starting");
    assert_eq!(fixture.snapshot.nodes[0]["status"], "pending");
    assert_eq!(fixture.loaded["status"], "idle");
}

#[test]
fn preserves_existing_run_start_time_but_assigns_new_attempt_and_root_times() {
    let mut fixture = fixture();
    fixture.snapshot.runs[0]["startedAt"] = json!(BEFORE);
    let batch = plan(&fixture, &mut ids()).unwrap();
    assert_eq!(batch[2].payload["startedAt"], BEFORE);
    assert_eq!(batch[3].payload["startedAt"], NOW);
    assert_eq!(batch[4].payload["startedAt"], NOW);
}

#[test]
fn refuses_scope_history_cross_attempt_and_malformed_identity_before_ids() {
    for (record, key, value) in [
        ("run", "status", json!("running")),
        ("run", "activeAttemptId", json!("another-attempt")),
        ("run", "ordinal", json!(2)),
        ("attempt", "reason", json!("retry")),
        ("attempt", "providerTurnId", json!("prior-turn")),
        ("node", "rootNodeId", json!("another-root")),
        ("node", "checkpointScopeId", json!("another-scope")),
        ("session", "driver", json!("other")),
        ("session", "id", json!("other-session")),
        ("session", "providerInstanceId", json!("another-provider")),
        ("session", "cwd", json!("/different-not-executed")),
        ("loaded", "ownerNodeId", json!("child")),
        ("loaded", "contextUsage", json!({"usedTokens":5})),
        (
            "loaded",
            "nativeThreadRef",
            json!({"driver":"acp","nativeId":"another-native","strength":"strong"}),
        ),
        ("loaded", "forkedFrom", json!("other-thread")),
        ("prompt", "notification", json!(true)),
        ("prompt_item", "messageId", json!("another-message")),
        ("prompt_item", "text", json!("different text")),
        ("prompt_item", "id", json!("fake-item-id")),
    ] {
        let mut fixture = fixture();
        let target = match record {
            "run" => &mut fixture.snapshot.runs[0],
            "attempt" => &mut fixture.snapshot.attempts[0],
            "node" => &mut fixture.snapshot.nodes[0],
            "session" => &mut fixture.session,
            "loaded" => &mut fixture.loaded,
            "prompt" => &mut fixture.snapshot.messages[0],
            "prompt_item" => &mut fixture.snapshot.turn_items[0],
            _ => unreachable!(),
        };
        target[key] = value;
        let mut ids = ids();
        assert!(plan(&fixture, &mut ids).is_err(), "{record}.{key}");
        assert_eq!(ids.issued(), 0);
    }

    let mut fixture = fixture();
    fixture
        .snapshot
        .provider_turns
        .push(json!({"id":"previous-turn"}));
    let mut ids = ids();
    assert!(plan(&fixture, &mut ids).is_err());
    assert_eq!(ids.issued(), 0);
}

#[test]
fn exact_planner_batch_appends_under_starting_fence_with_only_a_run_projection_probe() {
    let fixture = fixture();
    let events = plan(&fixture, &mut ids()).unwrap();
    let store = Store::open_memory().unwrap();
    store.connection().execute(
        "INSERT INTO orchestration_v2_projection_runs
          (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
         VALUES ('run-1','thread-1',1,'acp-fixture','acp-fixture','provider-thread-1','starting',?1,?2)",
        rusqlite::params![BEFORE, fixture.snapshot.runs[0].to_string()],
    ).unwrap();
    let thread = ThreadId::new("thread-1");
    let run = RunId::new("run-1");
    let attempt = RunAttemptId::new("attempt-1");
    let root = NodeId::new("root-1");
    let provider_thread = ProviderThreadId::new("provider-thread-1");
    let session = ProviderSessionId::new("session-1");
    let instance = ProviderInstanceId::new("acp-fixture");
    let target = || RunStartTarget {
        thread: &thread,
        run: &run,
        attempt: &attempt,
        root_node: &root,
        provider_thread: &provider_thread,
        provider_session: &session,
        instance: &instance,
        driver: "acp",
    };
    // The real multi-row projector is separate. This probe moves only the
    // fenced row so the transaction seam is exercised with the exact planner
    // batch without implying that the other four records were projected.
    let written = write_ordinary_root_start(&store, target(), &events, |tx, stored| {
        assert_eq!(stored.len(), 5);
        let updated = tx.execute(
            "UPDATE orchestration_v2_projection_runs
                SET status='running', payload_json=?1
              WHERE run_id='run-1' AND status='starting'",
            [stored[2].event.payload.to_string()],
        )?;
        assert_eq!(updated, 1);
        Ok(())
    })
    .unwrap();
    assert_eq!(written.len(), 5);
    let duplicate = write_ordinary_root_start(&store, target(), &events, |_, _| {
        panic!("duplicate must not invoke projection")
    });
    assert!(matches!(duplicate, Err(error) if error.0 == "run startup fence conflict"));
    let replay = EventStore::new(&store)
        .read_agent_events(&ReadQuery::default())
        .unwrap();
    assert_eq!(replay.len(), 5);
    for ((row, stored), planned) in replay.iter().zip(&written).zip(&events) {
        assert_eq!(u64::try_from(row.sequence).unwrap(), stored.sequence);
        assert!(row.command_id.is_none());
        assert_eq!(row.event, planned.to_wire());
    }
    for table in [
        "orchestration_command_receipts",
        "orchestration_v2_effect_outbox",
    ] {
        let rows: i64 = store
            .connection()
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0);
    }
}
