//! Pure planner for one ordinary fresh root's starting-to-running transition.
//!
//! Only already resolved provider/session records enter this function. It
//! neither opens them nor starts a turn, captures a checkpoint, writes to the
//! event log, or checks a live attempt. A future writer must fence the same
//! attempt in the starting state inside its own transaction.

use serde_json::{Value, json};

use crate::services::orch_engine::{
    errors::{Decoded, Invalid},
    event::{DomainEvent, EventBase, EventKind},
    ids::{
        CheckpointScopeId, EventId, IdAllocator, NodeId, ProviderInstanceId, ProviderSessionId,
        ProviderThreadId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    state::{ThreadState, field, record_id},
};

pub struct RootStartScope<'a> {
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub root_node: &'a NodeId,
    pub provider_thread: &'a ProviderThreadId,
    pub provider_session: &'a ProviderSessionId,
    pub checkpoint_scope: &'a CheckpointScopeId,
    pub instance: &'a ProviderInstanceId,
    pub driver: &'a str,
    pub native_thread_id: &'a str,
}

/// Outputs of an already resolved fixture session/thread selection, not IDs
/// supplied by the message or looked up by this planner.
pub struct ResolvedRootStart<'a> {
    pub provider_session: &'a Value,
    pub loaded_provider_thread: &'a Value,
}

/// Mirrors the ordinary five-event branch in ProviderTurnStartService.
/// Expect a complete fresh-thread snapshot, not a filtered subset used to
/// infer absence of history, handoffs, child state, or unfinished work.
pub fn plan_started_root_run(
    snapshot: &ThreadState,
    scope: RootStartScope<'_>,
    resolved: ResolvedRootStart<'_>,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Decoded<[DomainEvent; 5]> {
    let thread_id = scope.thread.as_str();
    let run_id = scope.run.as_str();
    let attempt_id = scope.attempt.as_str();
    let root_id = scope.root_node.as_str();
    let provider_thread_id = scope.provider_thread.as_str();
    let session_id = scope.provider_session.as_str();
    let checkpoint_id = scope.checkpoint_scope.as_str();
    let instance = scope.instance.as_str();

    let now = utc(started_at.as_str()).ok_or_else(|| invalid("malformed root start timestamp"))?;
    if ![
        thread_id,
        run_id,
        attempt_id,
        root_id,
        provider_thread_id,
        session_id,
        checkpoint_id,
        scope.native_thread_id,
    ]
    .into_iter()
    .all(entity)
        || !slug(scope.driver)
        || !slug(instance)
        || !snapshot.provider_turns.is_empty()
        || !snapshot.provider_sessions.is_empty()
        || !snapshot.context_handoffs.is_empty()
        || !snapshot.context_transfers.is_empty()
        || !snapshot.subagents.is_empty()
        || !snapshot.runtime_requests.is_empty()
        || !snapshot.checkpoints.is_empty()
        || !snapshot.plans.is_empty()
    {
        return Err(invalid("root start is outside the fresh fixture scope"));
    }
    let app = snapshot
        .thread
        .as_ref()
        .ok_or_else(|| invalid("missing app thread"))?;
    let requested_mode = field(app, "runtimeMode");
    let interaction = field(app, "interactionMode");
    if record_id(app) != Some(thread_id)
        || field(app, "providerInstanceId") != Some(instance)
        || !nullable_id(app, "activeProviderThreadId", provider_thread_id)
        || !["archivedAt", "deletedAt", "forkedFrom"]
            .into_iter()
            .all(|key| null(app, key))
        || ["delegatedFrom", "handoff", "linkOrigin", "workflowRun"]
            .into_iter()
            .any(|key| nonnull(app, key))
        || app.get("lineage").is_some_and(|lineage| {
            field(lineage, "rootThreadId") != Some(thread_id)
                || !null(lineage, "parentThreadId")
                || !null(lineage, "relationshipToParent")
                || nonnull(lineage, "sideChat")
        })
        || !matches!(
            requested_mode,
            Some("approval-required" | "auto-accept-edits" | "auto" | "full-access")
        )
        || !matches!(interaction, Some("default" | "plan"))
    {
        return Err(invalid("app thread is not an ordinary scoped root"));
    }

    let run = only(&snapshot.runs, run_id)?;
    let attempt = only(&snapshot.attempts, attempt_id)?;
    let node = only(&snapshot.nodes, root_id)?;
    let placeholder = only(&snapshot.provider_threads, provider_thread_id)?;
    let checkpoint = only(&snapshot.checkpoint_scopes, checkpoint_id)?;
    let user_id = field(run, "userMessageId")
        .filter(|id| entity(id))
        .ok_or_else(|| invalid("root start has no bound prompt"))?;
    let message = only(&snapshot.messages, user_id)?;
    let prompt_item_id = user_turn_item_id(user_id);
    let prompt_item = only(&snapshot.turn_items, &prompt_item_id)?;
    let run_model = run.get("modelSelection").and_then(Value::as_object);
    if !matches_fields(
        run,
        &[
            ("threadId", thread_id),
            ("providerInstanceId", instance),
            ("providerThreadId", provider_thread_id),
            ("rootNodeId", root_id),
            ("activeAttemptId", attempt_id),
            ("status", "starting"),
        ],
    ) || integer(run, "ordinal") != Some(1)
        || !is_at_or_before(run, "requestedAt", now)
        || !(null(run, "startedAt") || is_at_or_before(run, "startedAt", now))
        || !["completedAt", "checkpointId", "contextHandoffId"]
            .into_iter()
            .all(|key| null(run, key))
        || [
            "delegatedCompletion",
            "delegatedTaskId",
            "sourcePlanRef",
            "restartContinuationOfRunId",
            "usageLimitContinuationOfRunId",
            "manualContinuationOfRunId",
            "outputSchema",
            "output",
            "workspacePreparation",
        ]
        .into_iter()
        .any(|key| nonnull(run, key))
        || !run_model.is_some_and(|model| {
            model.get("instanceId").and_then(Value::as_str) == Some(instance)
                && model
                    .get("model")
                    .and_then(Value::as_str)
                    .is_some_and(entity)
        })
        || !matches_fields(
            message,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("nodeId", root_id),
                ("role", "user"),
                ("createdBy", "user"),
            ],
        )
        || !matches!(field(message, "creationSource"), Some("web" | "mobile"))
        || !field(message, "text").is_some_and(|text| {
            !text.trim().is_empty()
                && !text.trim_start().starts_with('/')
                && text.len() <= 64 * 1024
        })
        || !message.get("attachments").is_some_and(empty_array)
        || message.get("streaming").and_then(Value::as_bool) != Some(false)
        || [
            "scheduledTaskId",
            "senderThreadId",
            "linkedSender",
            "idleCompaction",
            "workflowScript",
            "notification",
            "delegatedCompletion",
            "context",
        ]
        .into_iter()
        .any(|key| nonnull(message, key))
    {
        return Err(invalid(
            "starting run or plain user prompt is outside the binding",
        ));
    }
    if !matches_fields(
        attempt,
        &[
            ("runId", run_id),
            ("rootNodeId", root_id),
            ("providerInstanceId", instance),
            ("providerThreadId", provider_thread_id),
            ("status", "pending"),
            ("reason", "initial"),
        ],
    ) || integer(attempt, "attemptOrdinal") != Some(1)
        || !["providerTurnId", "startedAt", "completedAt"]
            .into_iter()
            .all(|key| null(attempt, key))
        || attempt.get("nativeThreadId").is_some()
        || attempt.get("startedModes").is_some()
        || !matches_fields(
            node,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("rootNodeId", root_id),
                ("providerThreadId", provider_thread_id),
                ("kind", "root_turn"),
                ("status", "pending"),
                ("checkpointScopeId", checkpoint_id),
            ],
        )
        || node.get("countsForRun").and_then(Value::as_bool) != Some(true)
        || ![
            "parentNodeId",
            "providerTurnId",
            "nativeItemRef",
            "runtimeRequestId",
            "startedAt",
            "completedAt",
        ]
        .into_iter()
        .all(|key| null(node, key))
        || !matches_fields(
            checkpoint,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("nodeId", root_id),
                ("providerThreadId", provider_thread_id),
                ("kind", "root_run"),
            ],
        )
        || !null(checkpoint, "parentScopeId")
        || integer(checkpoint, "ordinalWithinParent") != Some(0)
        || checkpoint
            .get("advancesAppRunCount")
            .and_then(Value::as_bool)
            != Some(true)
        || !is_at_or_before(checkpoint, "createdAt", now)
    {
        return Err(invalid(
            "initial attempt, pending root node or checkpoint scope is not bound",
        ));
    }

    if !matches_fields(
        prompt_item,
        &[
            ("threadId", thread_id),
            ("runId", run_id),
            ("nodeId", root_id),
            ("providerThreadId", provider_thread_id),
            ("messageId", user_id),
            ("type", "user_message"),
            ("inputIntent", "turn_start"),
            ("status", "completed"),
            ("createdBy", "user"),
        ],
    ) || field(prompt_item, "creationSource") != field(message, "creationSource")
        || field(prompt_item, "text") != field(message, "text")
        || !matches!(integer(prompt_item, "ordinal"), Some(1 | 100))
        || !["providerTurnId", "nativeItemRef", "parentItemId", "title"]
            .into_iter()
            .all(|key| null(prompt_item, key))
        || !["startedAt", "completedAt", "updatedAt"]
            .into_iter()
            .all(|key| is_at_or_before(prompt_item, key, now))
        || !prompt_item.get("attachments").is_some_and(empty_array)
        || [
            "modelSwitch",
            "context",
            "senderThreadId",
            "scheduledTaskId",
            "notification",
            "delegatedCompletion",
        ]
        .into_iter()
        .any(|key| nonnull(prompt_item, key))
    {
        return Err(invalid(
            "the fresh root prompt item is missing or not bound",
        ));
    }

    let loaded = resolved.loaded_provider_thread;
    let session = resolved.provider_session;
    let provider_scope = &[
        ("id", provider_thread_id),
        ("appThreadId", thread_id),
        ("driver", scope.driver),
        ("providerInstanceId", instance),
    ];
    let scope_cwd = field(checkpoint, "cwd")
        .filter(|cwd| entity(cwd))
        .ok_or_else(|| invalid("root checkpoint scope has no trusted directory"))?;
    let reference = loaded.get("nativeThreadRef");
    let model = run["modelSelection"]["model"].as_str().unwrap_or_default();
    if !matches_fields(placeholder, provider_scope)
        || field(placeholder, "status") != Some("not_loaded")
        || !nullable_id(placeholder, "providerSessionId", session_id)
        || !nullable_id(placeholder, "ownerNodeId", root_id)
        || !null(placeholder, "nativeThreadRef")
        || !clean_fresh_thread(placeholder)
        || !is_at_or_before(placeholder, "createdAt", now)
        || !is_at_or_before(placeholder, "updatedAt", now)
        || !matches_fields(loaded, provider_scope)
        || field(loaded, "status") != Some("idle")
        || field(loaded, "providerSessionId") != Some(session_id)
        || loaded.get("ownerNodeId") != placeholder.get("ownerNodeId")
        || !clean_fresh_thread(loaded)
        || !is_at_or_before(loaded, "createdAt", now)
        || !is_at_or_before(loaded, "updatedAt", now)
        || !reference.is_some_and(|reference| {
            reference
                .as_object()
                .is_some_and(|record| record.len() == 3)
                && matches_fields(
                    reference,
                    &[
                        ("driver", scope.driver),
                        ("nativeId", scope.native_thread_id),
                        ("strength", "strong"),
                    ],
                )
        })
        || !matches_fields(
            session,
            &[
                ("id", session_id),
                ("driver", scope.driver),
                ("providerInstanceId", instance),
                ("status", "ready"),
                ("cwd", scope_cwd),
            ],
        )
        || !nullable_id(session, "model", model)
        || !null(session, "lastError")
        || !is_at_or_before(session, "createdAt", now)
        || !is_at_or_before(session, "updatedAt", now)
        || !session.get("capabilities").is_some_and(Value::is_object)
        || ["startupPhase", "startupPhaseThreadId"]
            .into_iter()
            .any(|key| nonnull(session, key))
    {
        return Err(invalid(
            "reserved provider thread or resolved fresh session is not bound",
        ));
    }

    let mut running_provider = loaded.clone();
    running_provider["contextUsage"] = Value::Null;
    running_provider["firstRunOrdinal"] = json!(1);
    running_provider["lastRunOrdinal"] = json!(1);
    running_provider["status"] = json!("active");
    running_provider["createdAt"] = placeholder["createdAt"].clone();
    running_provider["updatedAt"] = json!(started_at);

    let mut running_run = run.clone();
    running_run["status"] = json!("running");
    if running_run["startedAt"].is_null() {
        running_run["startedAt"] = json!(started_at);
    }
    let mut running_attempt = attempt.clone();
    running_attempt["nativeThreadId"] = json!(scope.native_thread_id);
    running_attempt["status"] = json!("running");
    running_attempt["startedAt"] = json!(started_at);
    running_attempt["startedModes"] =
        json!({"runtimeMode":requested_mode,"interactionMode":interaction});
    let mut running_node = node.clone();
    running_node["status"] = json!("running");
    running_node["startedAt"] = json!(started_at);

    let event_kinds = [
        "provider-session.updated",
        "provider-thread.updated",
        "run.updated",
        "run-attempt.updated",
        "node.updated",
    ]
    .map(EventKind::parse);
    let [
        Some(session_kind),
        Some(thread_kind),
        Some(run_kind),
        Some(attempt_kind),
        Some(node_kind),
    ] = event_kinds
    else {
        return Err(invalid("root start event kind is not registered"));
    };
    let base = |id: EventId| {
        let mut base = EventBase::server(id, scope.thread.clone(), started_at.clone());
        base.provider_instance_id = Some(scope.instance.clone());
        base
    };
    let provider_base = |id| base(id).with_provider(scope.driver, scope.instance.clone());
    let run_base = |id| {
        base(id)
            .with_run(scope.run.clone())
            .with_node(scope.root_node.clone())
    };
    Ok([
        DomainEvent::new(
            provider_base(ids.next_event_id()),
            session_kind,
            session.clone(),
        ),
        DomainEvent::new(
            provider_base(ids.next_event_id()),
            thread_kind,
            running_provider,
        ),
        DomainEvent::new(run_base(ids.next_event_id()), run_kind, running_run),
        DomainEvent::new(run_base(ids.next_event_id()), attempt_kind, running_attempt),
        DomainEvent::new(run_base(ids.next_event_id()), node_kind, running_node),
    ])
}

fn clean_fresh_thread(thread: &Value) -> bool {
    let fresh_ordinals = (null(thread, "firstRunOrdinal") && null(thread, "lastRunOrdinal"))
        || (integer(thread, "firstRunOrdinal") == Some(1)
            && integer(thread, "lastRunOrdinal") == Some(1));
    fresh_ordinals
        && ["nativeConversationHeadRef", "forkedFrom"]
            .into_iter()
            .all(|key| null(thread, key))
        && thread.get("handoffIds").is_some_and(empty_array)
        && thread.get("pendingBackgroundTasks").is_none_or(empty_array)
        && !["contextUsage", "goal", "nativeMetadata"]
            .into_iter()
            .any(|key| nonnull(thread, key))
}

/// IdAllocator.ts derives user turn items with encodeURIComponent exactly.
fn user_turn_item_id(message_id: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut item = String::from("turn-item:message:");
    for byte in message_id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            item.push(char::from(byte));
        } else {
            item.push('%');
            item.push(char::from(HEX[usize::from(byte >> 4)]));
            item.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    item
}

fn only<'a>(rows: &'a [Value], id: &str) -> Decoded<&'a Value> {
    match rows {
        [row] if record_id(row) == Some(id) => Ok(row),
        _ => Err(invalid(
            "fresh root snapshot lacks one uniquely scoped record",
        )),
    }
}

fn integer(record: &Value, key: &str) -> Option<i64> {
    record.get(key).and_then(Value::as_i64)
}

fn matches_fields(record: &Value, expected: &[(&str, &str)]) -> bool {
    expected
        .iter()
        .all(|(key, value)| field(record, key) == Some(*value))
}

fn null(record: &Value, key: &str) -> bool {
    record.get(key).is_some_and(Value::is_null)
}

fn nonnull(record: &Value, key: &str) -> bool {
    record.get(key).is_some_and(|value| !value.is_null())
}

fn nullable_id(record: &Value, key: &str, expected: &str) -> bool {
    null(record, key) || field(record, key) == Some(expected)
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn slug(value: &str) -> bool {
    value.len() <= 64
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn utc(text: &str) -> Option<jiff::Timestamp> {
    if text.ends_with('Z') {
        text.parse().ok()
    } else {
        None
    }
}

fn is_at_or_before(record: &Value, key: &str, bound: jiff::Timestamp) -> bool {
    field(record, key)
        .and_then(utc)
        .is_some_and(|instant| instant <= bound)
}

fn invalid(message: &str) -> Invalid {
    Invalid(message.to_owned())
}
