//! The queue drain against what the original orchestrator emits, captured by
//! `tools/capture-orch-queue-drain.mjs`, then the cases the capture cannot
//! reach without a provider runtime.

use serde_json::{Value, json};
use t3_native_server::services::orch_engine::{
    command::ServerCommand,
    decide_message::queue_drain::{self, Drained},
    decider::{DecideInput, RuntimePolicy},
    dispatch as engine_dispatch,
    ids::{IdAllocator, Timestamp},
    plan::Decided,
    state::ThreadState,
};
use t3_native_server::services::provider_instances::{self, Host};

const WORKSPACE: &str = "/capture-workspace";

fn projected(before: &Value) -> ThreadState {
    let list = |key: &str| before[key].as_array().cloned().unwrap_or_default();
    ThreadState {
        thread: Some(before["thread"].clone()),
        runs: list("runs"),
        attempts: list("attempts"),
        nodes: list("nodes"),
        subagents: list("subagents"),
        provider_sessions: list("providerSessions"),
        provider_threads: list("providerThreads"),
        provider_turns: list("providerTurns"),
        runtime_requests: list("runtimeRequests"),
        messages: list("messages"),
        plans: list("plans"),
        turn_items: list("turnItems"),
        checkpoint_scopes: list("checkpointScopes"),
        checkpoints: list("checkpoints"),
        context_handoffs: list("contextHandoffs"),
        context_transfers: list("contextTransfers"),
        ..ThreadState::default()
    }
}

/// What the comparison ignores: random event ids, the turn-item ordinal the
/// store renumbers on commit, and the provider-thread defaults the original's
/// event decode fills in.
fn comparable(mut event: Value) -> Value {
    let object = event.as_object_mut().unwrap();
    object.remove("id");
    let kind = object["type"].as_str().unwrap().to_owned();
    let payload = object.get_mut("payload").unwrap().as_object_mut().unwrap();
    if kind == "turn-item.updated" {
        payload.remove("ordinal");
    }
    if kind == "provider-thread.updated" {
        for (key, default) in [
            ("pendingBackgroundTasks", json!([])),
            ("contextUsage", Value::Null),
            ("nativeMetadata", Value::Null),
            ("goal", Value::Null),
        ] {
            if payload.get(key) == Some(&default) {
                payload.remove(key);
            }
        }
    }
    event
}

/// The effect id without the event id it ends in, which is random.
fn effect_id(id: &str) -> &str {
    id.rsplit_once(':').map_or(id, |(head, _)| head)
}

fn policy() -> RuntimePolicy {
    let host = Host {
        home: "/home/capture".into(),
        cwd: "/".into(),
        env: Default::default(),
    };
    RuntimePolicy {
        provider_instances: provider_instances::from_settings_text("{}", &host),
        project_workspace_root: Some(WORKSPACE.to_owned()),
        ..RuntimePolicy::default()
    }
}

fn capture() -> Vec<Value> {
    serde_json::from_str(include_str!("../fixtures/orch-queue-drain-capture.json")).unwrap()
}

fn captured_events(case: &Value, own: bool) -> Vec<Value> {
    case["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|stored| stored["commandId"].is_null() != own)
        .map(|stored| comparable(stored["event"].clone()))
        .collect()
}

/// A command's own `run.updated` events applied to the state they were decided
/// against, as the drain that follows them reads it.
fn after_command_events(mut state: ThreadState, case: &Value) -> ThreadState {
    let kind = case["command"]["type"].as_str().unwrap();
    if kind != "queue.resume" && kind != "queued-run.start" {
        return state;
    }
    for stored in case["events"].as_array().unwrap() {
        let event = &stored["event"];
        if stored["commandId"].is_null() || event["type"] != "run.updated" {
            continue;
        }
        let payload = event["payload"].clone();
        if let Some(run) = state.runs.iter_mut().find(|run| run["id"] == payload["id"]) {
            *run = payload;
        }
    }
    state
}

fn decode(command: &Value) -> ServerCommand {
    ServerCommand::decode_internal(command).unwrap()
}

#[test]
fn the_drain_writes_what_the_original_writes_for_every_captured_case() {
    let cases = capture();
    assert!(cases.len() >= 15);
    for case in &cases {
        let label = case["label"].as_str().unwrap();
        let command = decode(&case["command"]);
        if case["accepted"] == false {
            continue;
        }
        let state = after_command_events(projected(&case["before"]), case);
        let mut ids = IdAllocator::seeded((1..=20).map(|n| format!("event-{n}")));
        let drained = queue_drain::plan(
            &state,
            &policy(),
            &Timestamp::new(case["now"].as_str().unwrap()),
            &mut ids,
            &queue_drain::options_for(&command),
        );
        let expected = captured_events(case, false);
        let expected_effects: Vec<(String, Value)> = case["effects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|effect| {
                effect["id"]
                    .as_str()
                    .unwrap()
                    .starts_with("effect:command:system:")
            })
            .map(|effect| {
                (
                    effect_id(effect["id"].as_str().unwrap()).to_owned(),
                    effect["request"].clone(),
                )
            })
            .collect();
        match drained {
            Drained::Write { events, effects } => {
                let planned: Vec<Value> = events
                    .iter()
                    .map(|event| comparable(event.to_wire()))
                    .collect();
                assert_eq!(planned, expected, "{label}");
                let planned_effects: Vec<(String, Value)> = effects
                    .iter()
                    .map(|effect| {
                        (
                            effect_id(effect.id.as_str()).to_owned(),
                            effect.request.to_wire(),
                        )
                    })
                    .collect();
                assert_eq!(planned_effects, expected_effects, "{label}");
            }
            Drained::Nothing => {
                assert!(
                    expected.is_empty(),
                    "{label}: the original wrote {expected:?}"
                );
                assert!(expected_effects.is_empty(), "{label}");
            }
            Drained::Unported => panic!("{label}: the drain declined a captured case"),
            Drained::AwaitsCapture => panic!("{label}"),
        }
    }
}

fn decide(case: &Value) -> Decided {
    let command = decode(&case["command"]);
    let mut ids = IdAllocator::seeded((1..=20).map(|n| format!("event-{n}")));
    engine_dispatch::decide(DecideInput {
        state: &projected(&case["before"]),
        command: &command,
        now: Timestamp::new(case["now"].as_str().unwrap()),
        ids: &mut ids,
        policy: &policy(),
    })
    .expect("the command is decided")
}

#[test]
fn queue_commands_release_the_queue_or_refuse_as_the_original_does() {
    let cases = capture();
    let mut checked = 0;
    for case in &cases {
        let kind = case["command"]["type"].as_str().unwrap();
        if kind != "queue.resume" && kind != "queued-run.start" {
            continue;
        }
        checked += 1;
        let label = case["label"].as_str().unwrap();
        let decided = decide(case);
        if case["accepted"] == false {
            let rejection = decided.expect_err(label);
            assert_eq!(rejection.tag(), case["error"]["tag"], "{label}");
            assert_eq!(rejection.message(), case["error"]["message"], "{label}");
            assert_eq!(
                rejection
                    .user_facing_detail()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
                case["error"]["detail"],
                "{label}"
            );
            continue;
        }
        let plan = decided.unwrap_or_else(|rejection| panic!("{label}: {rejection:?}"));
        let planned: Vec<Value> = plan
            .events
            .iter()
            .map(|event| comparable(event.to_wire()))
            .collect();
        assert_eq!(planned, captured_events(case, true), "{label}");
        assert!(plan.effects.is_empty(), "{label}");
    }
    assert_eq!(checked, 7);
}

/// A thread with one finished run and the given queue, shaped as the
/// capture's `before` projections are.
fn waiting_case() -> Value {
    let cases = capture();
    cases
        .into_iter()
        .find(|case| case["command"]["threadId"] == "thread:send-start")
        .unwrap()
}

fn plan_for(state: &ThreadState, command: &Value, policy: &RuntimePolicy) -> Drained {
    queue_drain::plan(
        state,
        policy,
        &Timestamp::new("2026-12-01T10:01:00.000Z"),
        &mut IdAllocator::seeded((1..=20).map(|n| format!("event-{n}"))),
        &queue_drain::options_for(&decode(command)),
    )
}

mod declines {
    use super::*;

    fn send(case: &Value) -> Value {
        case["command"].clone()
    }

    fn unported(change: impl FnOnce(&mut ThreadState)) {
        let case = waiting_case();
        let mut state = projected(&case["before"]);
        change(&mut state);
        assert!(
            matches!(plan_for(&state, &send(&case), &policy()), Drained::Unported),
            "the drain should decline"
        );
    }

    #[test]
    fn a_queue_the_port_starts_is_the_baseline() {
        let case = waiting_case();
        let state = projected(&case["before"]);
        assert!(matches!(
            plan_for(&state, &send(&case), &policy()),
            Drained::Write { .. }
        ));
    }

    #[test]
    fn a_queued_notification_or_delegated_completion_is_left_waiting() {
        unported(|state| {
            state.messages[1]["notification"] = json!({"source": {"kind": "delegated_task"}});
        });
        unported(|state| {
            state.messages[1]["notification"] = json!({"source": {
                "kind": "monitor", "pullRequest": {"number": 7},
            }});
        });
        unported(|state| {
            state.messages[1]["delegatedCompletion"] = json!({"parentRunId": "run-1"});
        });
    }

    #[test]
    fn a_goal_a_fresh_context_or_a_continuation_is_left_waiting() {
        unported(|state| state.messages[1]["text"] = json!("/goal ship it"));
        unported(|state| state.runs[1]["freshContext"] = json!(true));
        unported(|state| state.runs[1]["restartContinuationOfRunId"] = json!("run-1"));
    }

    #[test]
    fn a_provider_switch_or_a_changed_selection_is_left_waiting() {
        unported(|state| {
            state.messages[1]["followsThreadSelection"] = json!(false);
            state.runs[1]["modelSelection"] = json!({"instanceId": "codex", "model": "other"});
        });
        unported(|state| {
            state.runs[1]["modelSelection"] = json!({"instanceId": "claudeAgent", "model": "x"});
            state.messages[1]["followsThreadSelection"] = json!(false);
        });
    }

    #[test]
    fn a_scope_that_was_never_prepared_is_left_waiting() {
        unported(|state| state.nodes[1]["checkpointScopeId"] = Value::Null);
        unported(|state| state.checkpoint_scopes[0]["cwd"] = json!("/somewhere/else"));
    }

    #[test]
    fn an_unread_steer_is_left_for_the_steer_port() {
        unported(|state| {
            let mut item = state.turn_items[0].clone();
            item["type"] = json!("user_message");
            item["inputIntent"] = json!("steer");
            item["status"] = json!("pending");
            item["runId"] = json!("run:thread:thread%3Asend-start:ordinal:1");
            item["messageId"] = state.messages[0]["id"].clone();
            state.messages[0]["runId"] = item["runId"].clone();
            state.turn_items.push(item);
        });
    }

    #[test]
    fn an_instance_this_server_cannot_run_is_left_waiting() {
        let case = waiting_case();
        let state = projected(&case["before"]);
        let none = RuntimePolicy::default();
        assert!(matches!(
            plan_for(&state, &send(&case), &none),
            Drained::Unported
        ));
    }
}

mod does_nothing {
    use super::*;

    fn nothing(change: impl FnOnce(&mut ThreadState)) {
        let case = waiting_case();
        let mut state = projected(&case["before"]);
        change(&mut state);
        assert!(matches!(
            plan_for(&state, &case["command"], &policy()),
            Drained::Nothing
        ));
    }

    #[test]
    fn an_active_run_an_archived_thread_or_a_moving_thread_starts_nothing() {
        nothing(|state| state.runs[0]["status"] = json!("running"));
        nothing(|state| {
            state.thread.as_mut().unwrap()["archivedAt"] = json!("2026-12-01T10:00:00.000Z")
        });
        nothing(|state| state.thread.as_mut().unwrap()["handoff"] = json!({"state": "departing"}));
    }

    #[test]
    fn a_queue_that_is_all_held_starts_nothing() {
        nothing(|state| state.runs[1]["queueHeld"] = json!(true));
    }

    #[test]
    fn a_usage_limit_that_nothing_has_run_past_holds_the_queue() {
        nothing(|state| {
            let failed_at = "2026-12-01T10:00:09.000Z";
            state.runs[0]["status"] = json!("failed");
            state.runs[0]["completedAt"] = json!(failed_at);
            state.runs[0]["startedAt"] = json!(failed_at);
            state.turn_items.push(json!({
                "id": "item-failure", "type": "error", "status": "failed",
                "runId": state.runs[0]["id"], "nodeId": state.runs[0]["rootNodeId"],
                "ordinal": 9, "updatedAt": failed_at,
                "failure": {"class": "usage_limit", "message": "limit"},
            }));
        });
    }

    #[test]
    fn a_runtime_mode_above_the_ceiling_starts_nothing() {
        let case = waiting_case();
        let state = projected(&case["before"]);
        let capped = RuntimePolicy {
            max_runtime_mode: t3_native_server::services::orch_engine::errors::RuntimeMode::parse(
                "approval-required",
            ),
            ..policy()
        };
        assert!(matches!(
            plan_for(&state, &case["command"], &capped),
            Drained::Nothing
        ));
    }
}

mod holds {
    use super::*;

    #[test]
    fn a_disabled_instance_holds_every_queued_run() {
        let case = waiting_case();
        let state = projected(&case["before"]);
        let settings = json!({
            "projectSettingsOverrides": {"project-1": {"providerInstances": {"codex": {"enabled": false}}}}
        });
        let held = RuntimePolicy {
            server_settings: settings.as_object().cloned(),
            ..policy()
        };
        let Drained::Write { events, effects } = plan_for(&state, &case["command"], &held) else {
            panic!("the drain should hold the queue");
        };
        assert!(effects.is_empty());
        assert_eq!(events.len(), 1);
        let wire = events[0].to_wire();
        assert_eq!(wire["type"], "run.updated");
        assert_eq!(wire["payload"]["queueHeld"], true);
        assert_eq!(wire["payload"]["status"], "queued");
    }

    #[test]
    fn a_failed_worktree_setup_holds_the_queue_when_its_run_ended() {
        let case = waiting_case();
        let mut state = projected(&case["before"]);
        state.runs[0]["status"] = json!("failed");
        state.runs[0]["startedAt"] = Value::Null;
        state.runs[0]["completedAt"] = json!("2026-12-01T10:00:09.000Z");
        state.runs[0]["workspacePreparation"] = json!({"type": "worktree"});
        let Drained::Write { events, .. } = plan_for(&state, &case["command"], &policy()) else {
            panic!("the drain should hold the queue");
        };
        assert_eq!(events[0].to_wire()["payload"]["queueHeld"], true);
    }
}

mod through_sqlite {
    use super::*;
    use t3_native_server::services::orch_engine::{
        self, DISPATCH_COMMAND,
        decider::ProjectRow,
        event::{DomainEvent, EventBase, EventKind, EventQuery},
        ids::{EventId, RunId, ThreadId},
        sqlite_store,
        store::Store as EngineStore,
    };
    use t3_native_server::services::orchestration::db::Store;
    use t3_native_server::services::{self, Dispatch, Lane, ServiceContext};

    const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
    const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
    const ROOT: &str = "/work/engine";
    const ENDED: &str = "2026-12-01T10:30:00.000Z";

    fn context(state_dir: &std::path::Path) -> ServiceContext {
        Lane {
            state_dir: state_dir.to_owned(),
            workspace_root: std::env::temp_dir(),
        }
        .context(&["orchestration:operate", "orchestration:read"])
    }

    async fn dispatch(ctx: &ServiceContext, payload: &Value) -> Result<Value, Value> {
        match orch_engine::dispatch(ctx, DISPATCH_COMMAND, payload).await {
            Some(Dispatch::Success(value)) => Ok(value),
            Some(Dispatch::Failure(error)) => Err(error),
            _ => panic!("dispatchCommand went unanswered"),
        }
    }

    async fn projection(ctx: &ServiceContext) -> Value {
        match services::route(
            ctx,
            "viewer",
            "orchestration.getThreadProjection",
            &json!({"threadId": THREAD}),
        )
        .await
        {
            Some(Dispatch::Success(value)) => value,
            _ => panic!("projection read failed"),
        }
    }

    fn add_project(dir: &std::path::Path) {
        Store::open(dir)
            .unwrap()
            .connection()
            .execute(
                "INSERT INTO projection_projects
                     (project_id, title, workspace_root, scripts_json, created_at, updated_at)
                 VALUES (?1, 'Engine', ?2, '[]', '2026-12-01T00:00:00.000Z',
                         '2026-12-01T00:00:00.000Z')",
                [PROJECT, ROOT],
            )
            .unwrap();
    }

    fn effect_ids(dir: &std::path::Path) -> Vec<String> {
        let store = Store::open(dir).unwrap();
        let mut statement = store
            .connection()
            .prepare("SELECT effect_id FROM orchestration_v2_effect_outbox ORDER BY rowid")
            .unwrap();
        statement
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn run_id(ordinal: u32) -> String {
        format!("run:thread:{THREAD}:ordinal:{ordinal}")
    }

    fn send(command: &str, message: &str, mode: &str) -> Value {
        json!({
            "type": "message.dispatch", "commandId": command, "threadId": THREAD,
            "messageId": message, "text": message, "attachments": [],
            "dispatchMode": {"type": mode},
            "createdBy": "user", "creationSource": "web",
        })
    }

    /// A thread whose first run is started, with a second message queued
    /// behind it.
    async fn queued_behind_a_run() -> (tempfile::TempDir, ServiceContext) {
        let dir = tempfile::tempdir().unwrap();
        let ctx = context(dir.path());
        add_project(dir.path());
        let store = sqlite_store::shared(dir.path()).unwrap();
        let create = ServerCommand::decode_internal(&json!({
            "type": "thread.create", "commandId": "cmd-create", "threadId": THREAD,
            "projectId": PROJECT, "title": "Port the engine",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
            "runtimeMode": "full-access", "interactionMode": "default",
            "branch": null, "worktreePath": null,
            "createdBy": "agent", "creationSource": "web",
            "initialMessage": {"messageId": "m-1", "text": "one", "attachments": []},
        }))
        .unwrap();
        let policy = RuntimePolicy {
            provider_instances: provider_instances::load(dir.path()),
            projects: vec![ProjectRow {
                id: PROJECT.into(),
                workspace_root: ROOT.into(),
                archived: false,
            }],
            ..RuntimePolicy::default()
        };
        orch_engine::execute(store.as_ref(), &create, &policy)
            .await
            .unwrap();
        dispatch(&ctx, &send("cmd-two", "m-2", "queue_after_active"))
            .await
            .unwrap();
        (dir, ctx)
    }

    /// The run's row rewritten as a provider event would: what the projection
    /// holds, with `change` applied.
    fn run_update(run: &Value, change: Value) -> DomainEvent {
        let mut payload = run.clone();
        for (key, value) in change.as_object().unwrap() {
            payload[key] = value.clone();
        }
        let mut base = EventBase::server(
            EventId::new(format!("event-{}-{}", payload["id"], payload["status"])),
            ThreadId::new(THREAD),
            Timestamp::new(ENDED),
        );
        base.run_id = Some(RunId::new(run["id"].as_str().unwrap()));
        DomainEvent::new(base, EventKind::parse("run.updated").unwrap(), payload)
    }

    fn write(dir: &std::path::Path, events: Vec<DomainEvent>) {
        sqlite_store::shared(dir)
            .unwrap()
            .write_provider_events(&ThreadId::new(THREAD), None, events, &[])
            .unwrap();
    }

    fn first_run_ended() -> Value {
        json!({"status": "completed", "completedAt": ENDED})
    }

    async fn drain(dir: &std::path::Path, capture_failed: bool) {
        queue_drain::after_run_ended_in(dir, &ThreadId::new(THREAD), &run_id(1), capture_failed)
            .await;
    }

    async fn system_kinds(dir: &std::path::Path) -> Vec<String> {
        sqlite_store::shared(dir)
            .unwrap()
            .read_events(&EventQuery {
                thread_id: Some(ThreadId::new(THREAD)),
                ..EventQuery::default()
            })
            .await
            .unwrap()
            .into_iter()
            .filter(|stored| stored.command_id.is_none())
            .map(|stored| stored.event.to_wire()["type"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_run_that_ends_starts_the_message_queued_behind_it_once() {
        let (dir, ctx) = queued_behind_a_run().await;
        assert_eq!(projection(&ctx).await["runs"][1]["status"], "queued");
        let before = effect_ids(dir.path());

        let read = projection(&ctx).await;
        write(
            dir.path(),
            vec![run_update(&read["runs"][0], first_run_ended())],
        );
        drain(dir.path(), false).await;

        let read = projection(&ctx).await;
        assert_eq!(read["runs"][1]["status"], "starting");
        assert_eq!(read["runs"][1]["queuePosition"], Value::Null);
        assert_eq!(
            system_kinds(dir.path()).await[1..],
            [
                "provider-thread.updated",
                "turn-item.updated",
                "run.updated"
            ]
        );
        let started: Vec<String> = effect_ids(dir.path())
            .into_iter()
            .filter(|id| !before.contains(id))
            .collect();
        assert_eq!(started.len(), 1);
        assert!(
            started[0].starts_with(&format!(
                "effect:command:system:start-queued:{0}:provider-turn.start:{0}:",
                run_id(2)
            )),
            "{started:?}"
        );

        drain(dir.path(), false).await;
        assert_eq!(effect_ids(dir.path()).len(), before.len() + 1);
    }

    #[tokio::test]
    async fn a_run_still_going_starts_nothing() {
        let (dir, ctx) = queued_behind_a_run().await;
        drain(dir.path(), false).await;
        assert_eq!(projection(&ctx).await["runs"][1]["status"], "queued");
    }

    #[tokio::test]
    async fn a_run_awaiting_its_capture_waits_until_the_capture_gives_up() {
        let (dir, ctx) = queued_behind_a_run().await;
        let read = projection(&ctx).await;
        write(
            dir.path(),
            vec![run_update(&read["runs"][0], first_run_ended())],
        );
        let store = Store::open(dir.path()).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO orchestration_v2_effect_outbox
                     (effect_id, command_id, thread_id, effect_type, payload_json, status,
                      attempt_count, available_at, created_at, updated_at)
                 VALUES (?1, 'cmd-capture', ?2, 'checkpoint.capture', '{}', 'pending', 0,
                         ?3, ?3, ?3)",
                [
                    format!("effect:checkpoint.capture:{}", run_id(1)),
                    THREAD.to_owned(),
                    ENDED.to_owned(),
                ],
            )
            .unwrap();
        drain(dir.path(), false).await;
        assert_eq!(projection(&ctx).await["runs"][1]["status"], "queued");

        store
            .connection()
            .execute(
                "UPDATE orchestration_v2_effect_outbox SET status = 'failed'",
                [],
            )
            .unwrap();
        drain(dir.path(), true).await;
        assert_eq!(projection(&ctx).await["runs"][1]["status"], "starting");
    }

    #[tokio::test]
    async fn a_send_after_a_run_ended_starts_the_waiting_message_before_it() {
        let (dir, ctx) = queued_behind_a_run().await;
        let read = projection(&ctx).await;
        write(
            dir.path(),
            vec![run_update(&read["runs"][0], first_run_ended())],
        );
        dispatch(&ctx, &send("cmd-three", "m-3", "start_immediately"))
            .await
            .unwrap();
        let read = projection(&ctx).await;
        let runs = read["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[1]["status"], "starting");
        assert_eq!(runs[1]["userMessageId"], "m-2");
        assert_eq!(runs[2]["userMessageId"], "m-3");
        assert_eq!(runs[2]["status"], "queued");
        assert_eq!(
            system_kinds(dir.path()).await[1..],
            [
                "provider-thread.updated",
                "turn-item.updated",
                "run.updated"
            ]
        );
    }

    #[tokio::test]
    async fn resuming_a_held_queue_releases_and_starts_its_first_message() {
        let (dir, ctx) = queued_behind_a_run().await;
        let read = projection(&ctx).await;
        write(
            dir.path(),
            vec![
                run_update(&read["runs"][0], first_run_ended()),
                run_update(&read["runs"][1], json!({"queueHeld": true})),
            ],
        );
        dispatch(
            &ctx,
            &json!({"type": "queue.resume", "commandId": "cmd-resume", "threadId": THREAD}),
        )
        .await
        .unwrap();
        let read = projection(&ctx).await;
        assert_eq!(read["runs"][1]["status"], "starting");
        assert_eq!(read["runs"][1]["queueHeld"], false);
        assert!(
            effect_ids(dir.path())
                .iter()
                .any(|id| id.starts_with("effect:command:system:start-queued:"))
        );
    }

    #[tokio::test]
    async fn a_queue_the_port_cannot_start_stays_held_and_the_resume_commits_nothing() {
        let (dir, ctx) = queued_behind_a_run().await;
        let read = projection(&ctx).await;
        write(
            dir.path(),
            vec![
                run_update(&read["runs"][0], first_run_ended()),
                run_update(
                    &read["runs"][1],
                    json!({"queueHeld": true, "freshContext": true}),
                ),
            ],
        );
        dispatch(
            &ctx,
            &json!({"type": "queue.resume", "commandId": "cmd-resume", "threadId": THREAD}),
        )
        .await
        .unwrap_err();
        let read = projection(&ctx).await;
        assert_eq!(read["runs"][1]["queueHeld"], true);
        assert_eq!(read["runs"][1]["status"], "queued");
    }
}
