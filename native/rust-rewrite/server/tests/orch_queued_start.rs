use serde_json::{Value, json};
use services::orch_engine::{
    command::ServerCommand,
    ids::{ProjectId, ProviderInstanceId, RunId},
    state::ThreadState,
};
use t3_native_server::services;

use t3_native_server::services::orch_engine::queued_start::{
    ManualQueueStartCandidate, ManualQueueStartError as Error, ManualQueueStartPolicy,
    ManualUsageLimitEvidence, check_manual_queued_start,
};

const EARLY: &str = "2026-12-06T18:59:00.000Z";
const LATE: &str = "2026-12-06T19:00:00.000Z";

fn queued(id: &str, message: &str, ordinal: u64, held: bool) -> Value {
    json!({
        "id":id,"threadId":"thread-1","userMessageId":message,"providerInstanceId":"fixture-acp",
        "modelSelection":{"instanceId":"fixture-acp","model":"fixture-model"},"status":"queued",
        "ordinal":ordinal,"queueHeld":held,"startedAt":null,"completedAt":null,"contextHandoffId":null
    })
}

fn prompt(id: &str, run: &str) -> Value {
    json!({
        "id":id,"threadId":"thread-1","runId":run,"createdBy":"user","creationSource":"web",
        "role":"user","streaming":false,"text":"A disposable fixture prompt.","attachments":[]
    })
}

fn state() -> ThreadState {
    ThreadState {
        thread: Some(json!({
            "id":"thread-1","projectId":"project-1","archivedAt":null,"deletedAt":null,
            "worktreePath":null,"providerInstanceId":"different-thread-selection",
            "lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"thread-1"}
        })),
        runs: vec![
            queued("first", "message-first", 1, false),
            queued("second", "message-second", 2, true),
        ],
        messages: vec![
            prompt("message-first", "first"),
            prompt("message-second", "second"),
        ],
        ..ThreadState::default()
    }
}

fn command(tag: &str, id: Value) -> ServerCommand {
    ServerCommand::decode_client(&json!({
        "type":tag,"commandId":"manual-command-1","threadId":"thread-1","runId":id
    }))
    .unwrap()
}

fn check(
    snapshot: &ThreadState,
    command: &ServerCommand,
    project: &str,
    instance: &str,
    enabled: bool,
    blocked: Option<&str>,
) -> Result<ManualQueueStartCandidate, Error> {
    let blocked = blocked.map(RunId::new);
    check_manual_queued_start(
        snapshot,
        command,
        &ManualQueueStartPolicy {
            project: &ProjectId::new(project),
            provider: &ProviderInstanceId::new(instance),
            provider_enabled: enabled,
            usage_limit: blocked.as_ref().map_or(
                ManualUsageLimitEvidence::Clear,
                ManualUsageLimitEvidence::BlockedRun,
            ),
        },
    )
}

fn simple(snapshot: &ThreadState) -> Result<ManualQueueStartCandidate, Error> {
    check(
        snapshot,
        &command("queued-run.start", json!("second")),
        "project-1",
        "fixture-acp",
        true,
        None,
    )
}

fn executed(
    id: &str,
    ordinal: u64,
    provider: &str,
    status: &str,
    started: Option<&str>,
    completed: &str,
) -> Value {
    json!({
        "id":id,"threadId":"thread-1","ordinal":ordinal,"providerInstanceId":provider,"status":status,
        "startedAt":started,"completedAt":completed
    })
}

#[test]
fn manual_preflight_selects_requested_held_run_and_uses_its_model_without_mutating_queue() {
    let snapshot = state();
    let selected = simple(&snapshot).unwrap();
    assert_eq!(selected.thread.as_str(), "thread-1");
    assert_eq!(selected.run.as_str(), "second");
    assert_eq!(selected.message.as_str(), "message-second");
    assert_eq!(selected.provider.as_str(), "fixture-acp");
    assert!(selected.was_held);
    assert_eq!(snapshot, state());

    let first = check(
        &snapshot,
        &command("queued-run.start", json!("first")),
        "project-1",
        "fixture-acp",
        true,
        None,
    )
    .unwrap();
    assert!(!first.was_held);
    assert_eq!(first.run.as_str(), "first");
}

#[test]
fn rejects_active_siblings_unknown_run_ambiguous_rows_and_automatic_deliveries() {
    let mut snapshot = state();
    for status in ["preparing", "running", "starting", "waiting"] {
        snapshot.runs[0]["status"] = json!(status);
        assert_eq!(simple(&snapshot), Err(Error::ActiveSibling));
    }
    let mut snapshot = state();
    snapshot.runs[1]["status"] = json!("completed");
    assert_eq!(simple(&snapshot), Err(Error::MissingQueuedRun));
    let mut snapshot = state();
    snapshot.messages.pop();
    assert_eq!(simple(&snapshot), Err(Error::InvalidSnapshot));
    let mut snapshot = state();
    snapshot.runs.push(snapshot.runs[1].clone());
    assert_eq!(simple(&snapshot), Err(Error::InvalidSnapshot));
    let mut snapshot = state();
    snapshot.runs[1]["threadId"] = json!("other-thread");
    assert_eq!(simple(&snapshot), Err(Error::InvalidSnapshot));

    for (key, value) in [
        ("notification", json!({"source":{"kind":"monitor"}})),
        ("delegatedCompletion", json!({"parentRunId":"parent-run"})),
        ("followsThreadSelection", json!(true)),
        ("context", json!({"guest":{"id":"guest-1"}})),
        ("role", json!("assistant")),
        ("text", json!("/compact")),
    ] {
        // An automatic sibling also falls outside this safe receipt gate,
        // since the original unholds all queued runs after acceptance.
        let mut snapshot = state();
        snapshot.messages[0][key] = value;
        assert_eq!(simple(&snapshot), Err(Error::UnsupportedPrompt), "{key}");
    }
}

#[test]
fn disabled_provider_wrong_project_moving_thread_and_older_failed_worktree_are_blocked() {
    let send = command("queued-run.start", json!("second"));
    assert_eq!(
        check(&state(), &send, "other-project", "fixture-acp", true, None),
        Err(Error::UnresolvedProviderPolicy)
    );
    assert_eq!(
        check(&state(), &send, "project-1", "other-instance", true, None),
        Err(Error::UnresolvedProviderPolicy)
    );
    assert_eq!(
        check(&state(), &send, "project-1", "fixture-acp", false, None),
        Err(Error::ProviderDisabled)
    );

    let mut snapshot = state();
    snapshot.thread.as_mut().unwrap()["archivedAt"] = json!(LATE);
    assert_eq!(simple(&snapshot), Err(Error::InactiveThread));
    let mut snapshot = state();
    snapshot.thread.as_mut().unwrap()["handoff"] = json!({"state":"moving"});
    assert_eq!(simple(&snapshot), Err(Error::UnsupportedPrompt));
    let mut snapshot = state();
    snapshot.thread.as_mut().unwrap()["guestShare"] = json!({"id":"guest"});
    assert_eq!(simple(&snapshot), Err(Error::UnsupportedPrompt));
    let mut snapshot = state();
    let mut failed = executed("worktree-failure", 6, "fixture-acp", "failed", None, EARLY);
    failed["workspacePreparation"] = json!({"type":"worktree"});
    snapshot.runs.push(failed);
    snapshot.runs.push(executed(
        "later",
        7,
        "other-provider",
        "completed",
        Some(EARLY),
        LATE,
    ));
    assert_eq!(simple(&snapshot), Err(Error::WorktreeSetupPending));
    snapshot.thread.as_mut().unwrap()["worktreePath"] = json!("/not-executed");
    assert!(simple(&snapshot).is_ok());
}

#[test]
fn manual_limit_blocks_only_the_latest_executed_run_and_rejects_unscoped_evidence() {
    let send = command("queued-run.start", json!("second"));
    let assess = |snapshot: &ThreadState, blocked: Option<&str>| {
        check(snapshot, &send, "project-1", "fixture-acp", true, blocked)
    };
    let mut snapshot = state();
    snapshot.runs.push(executed(
        "limited",
        5,
        "fixture-acp",
        "failed",
        Some(EARLY),
        LATE,
    ));
    snapshot.runs.push(executed(
        "cancelled-unstarted",
        8,
        "fixture-acp",
        "cancelled",
        None,
        LATE,
    ));
    assert_eq!(assess(&snapshot, Some("limited")), Err(Error::UsageLimit));

    // Higher run ordinal is not the same as later completion for held queues.
    snapshot.runs.push(executed(
        "earlier",
        9,
        "other-provider",
        "completed",
        Some(EARLY),
        EARLY,
    ));
    assert_eq!(assess(&snapshot, Some("limited")), Err(Error::UsageLimit));
    snapshot.runs.push(executed(
        "later",
        10,
        "other-provider",
        "completed",
        Some(EARLY),
        LATE,
    ));
    assert!(assess(&snapshot, Some("limited")).is_ok());
    assert_eq!(
        assess(&snapshot, Some("later")),
        Err(Error::UnresolvedProviderPolicy)
    );
    assert_eq!(
        assess(&snapshot, Some("unknown")),
        Err(Error::UnresolvedProviderPolicy)
    );
}

#[test]
fn rejects_nonmanual_and_malformed_command_targets() {
    assert_eq!(
        check(
            &state(),
            &command("queued-run.cancel", json!("second")),
            "project-1",
            "fixture-acp",
            true,
            None
        ),
        Err(Error::InvalidCommand)
    );
    assert_eq!(
        check(
            &state(),
            &command("queued-run.start", json!(7)),
            "project-1",
            "fixture-acp",
            true,
            None
        ),
        Err(Error::InvalidCommand)
    );
}
