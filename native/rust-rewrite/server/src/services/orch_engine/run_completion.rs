//! Pure fixture planners for ordinary completion and interruption settlement.
//!
//! The pinned RunExecutionService commits this after provider ingestion, using
//! a current-attempt/running compare-and-swap. This planner never appends,
//! publishes, captures a checkpoint, or treats a snapshot as an atomic fence.

use serde_json::{Value, json};

use super::completion_snapshot_sqlite::LaunchTerminalItems;

use crate::services::orch_engine::errors::{Decoded, Invalid};
use crate::services::orch_engine::event::{DomainEvent, EventBase, EventKind};
use crate::services::orch_engine::ids::{
    CheckpointScopeId, CommandId, EffectId, EventId, IdAllocator, NodeId, ProviderInstanceId,
    ProviderThreadId, ProviderTurnId, RunAttemptId, RunId, ThreadId, Timestamp,
};
use crate::services::orch_engine::ingest::{
    PendingNativeInputCounts, TextBinding, normalize_completed_root_terminal,
    normalize_interrupted_root_terminal,
};
use crate::services::orch_engine::interrupt_result::plan_wire_second_interrupt_result;
use crate::services::orch_engine::interrupt_result::{
    InterruptResultBinding, InterruptResultInput, InterruptResultScope,
    plan_bound_second_interrupt_result, plan_generated_second_interrupt_result,
    plan_interrupt_result,
};
use crate::services::orch_engine::provider::AdapterEvent;
use crate::services::orch_engine::state::{ThreadState, field, record_id};

#[derive(Clone, Copy)]
pub struct RootCompletionScope<'a> {
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub root_node: &'a NodeId,
    pub provider_thread: &'a ProviderThreadId,
    pub provider_turn: &'a ProviderTurnId,
    pub checkpoint_scope: &'a CheckpointScopeId,
    pub instance: &'a ProviderInstanceId,
    pub driver: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletedRootRunPlan {
    pub events: [DomainEvent; 4],
    /// Evidence of what the original queues, not an executable outbox type.
    pub checkpoint: CheckpointCaptureIntent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterruptedRootRunPlan {
    pub events: [DomainEvent; 5],
    /// Evidence of what the original queues, not an executable outbox type.
    pub checkpoint: CheckpointCaptureIntent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointCaptureIntent {
    pub id: EffectId,
    pub command_id: CommandId,
    pub thread_id: ThreadId,
    pub request: Value,
}

/// Supply a complete, authoritative synthetic thread snapshot, not a
/// filtered projection. This deliberately looks at a single ordinary active
/// root run with a finished provider turn and no product side work such as
/// handoffs, pending inputs, interruption or abandoned provider turns.
/// A future writer must recheck the live run + attempt inside its transaction.
pub fn plan_completed_root_run(
    snapshot: &ThreadState,
    scope: RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Decoded<CompletedRootRunPlan> {
    let plan = plan_root_run(
        snapshot,
        scope,
        source,
        terminal,
        completed_at,
        ids,
        Outcome::Completed,
    )?;
    Ok(CompletedRootRunPlan {
        events: [plan.attempt, plan.run, plan.node, plan.provider_thread],
        checkpoint: plan.checkpoint,
    })
}

/// Completion from a real launch-specific SQLite snapshot. Only the exact
/// proved preparation item is allowed; the ordinary planner remains strict.
pub(super) fn plan_completed_launched_root_run(
    snapshot: &ThreadState,
    scope: RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
    proof: &LaunchTerminalItems,
) -> Decoded<CompletedRootRunPlan> {
    if !proof.matches(snapshot) {
        return Err(invalid("launch terminal item proof changed"));
    }
    let plan = plan_root_run(
        snapshot,
        scope,
        source,
        terminal,
        completed_at,
        ids,
        Outcome::Launch(proof),
    )?;
    Ok(CompletedRootRunPlan {
        events: [plan.attempt, plan.run, plan.node, plan.provider_thread],
        checkpoint: plan.checkpoint,
    })
}

/// Plan the first ordinary interrupted ACP root only after observing the
/// interrupted provider turn and terminal, and the committed Stop item.
pub fn plan_interrupted_root_run(
    snapshot: &ThreadState,
    scope: RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Decoded<InterruptedRootRunPlan> {
    plan_interruption(
        snapshot,
        scope,
        source,
        terminal,
        completed_at,
        ids,
        Outcome::Interrupted(InterruptResultScope::Legacy(
            InterruptResultBinding::Ordinary,
        )),
    )
}

pub(super) fn plan_generated_second_interrupted_root_run(
    snapshot: &ThreadState,
    scope: RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Decoded<InterruptedRootRunPlan> {
    plan_interruption(
        snapshot,
        scope,
        source,
        terminal,
        completed_at,
        ids,
        Outcome::Interrupted(InterruptResultScope::Legacy(
            InterruptResultBinding::GeneratedSecond,
        )),
    )
}

/// Plan the second interruption only for a proved, exact wire fixture.
pub(super) fn plan_wire_second_interrupted_root_run(
    snapshot: &ThreadState,
    scope: RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Decoded<InterruptedRootRunPlan> {
    plan_interruption(
        snapshot,
        scope,
        source,
        terminal,
        completed_at,
        ids,
        Outcome::Interrupted(InterruptResultScope::Legacy(
            InterruptResultBinding::WireSecond,
        )),
    )
}

/// Dedicated bound ordinal-two interruption planner. The caller must own
/// a proved snapshot and the independent confirmed Stop lease.
#[allow(dead_code, reason = "bound second Stop settlement is not wired yet")]
pub(super) fn plan_bound_second_interrupted_root_run(
    snapshot: &ThreadState,
    scope: RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
    binding: &super::bound_acp_start::BoundAcpStart,
) -> Decoded<InterruptedRootRunPlan> {
    plan_interruption(
        snapshot,
        scope,
        source,
        terminal,
        completed_at,
        ids,
        Outcome::Interrupted(InterruptResultScope::BoundSecond(binding)),
    )
}

fn plan_interruption(
    snapshot: &ThreadState,
    scope: RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
    outcome: Outcome<'_>,
) -> Decoded<InterruptedRootRunPlan> {
    let plan = plan_root_run(
        snapshot,
        scope,
        source,
        terminal,
        completed_at,
        ids,
        outcome,
    )?;
    let result = plan
        .result
        .ok_or_else(|| invalid("missing root interrupt result"))?;
    Ok(InterruptedRootRunPlan {
        // RunExecutionService appends the Stop result just after the attempt.
        events: [
            plan.attempt,
            result,
            plan.run,
            plan.node,
            plan.provider_thread,
        ],
        checkpoint: plan.checkpoint,
    })
}

#[derive(Clone, Copy)]
enum Outcome<'a> {
    Completed,
    Launch(&'a LaunchTerminalItems),
    Interrupted(InterruptResultScope<'a>),
}

impl Outcome<'_> {
    fn status(self) -> &'static str {
        match self {
            Self::Completed | Self::Launch(_) => "completed",
            Self::Interrupted(_) => "interrupted",
        }
    }
}

struct RootRunPlan {
    attempt: DomainEvent,
    result: Option<DomainEvent>,
    run: DomainEvent,
    node: DomainEvent,
    provider_thread: DomainEvent,
    checkpoint: CheckpointCaptureIntent,
}

fn plan_root_run(
    snapshot: &ThreadState,
    scope: RootCompletionScope<'_>,
    source: &ProviderInstanceId,
    terminal: &AdapterEvent,
    completed_at: &Timestamp,
    ids: &mut IdAllocator,
    outcome: Outcome<'_>,
) -> Decoded<RootRunPlan> {
    let interrupted = matches!(outcome, Outcome::Interrupted(_));
    let status = outcome.status();
    let Some(thread) = snapshot.thread.as_ref() else {
        return Err(invalid("missing root completion thread"));
    };
    let thread_id = scope.thread.as_str();
    let run_id = scope.run.as_str();
    let attempt_id = scope.attempt.as_str();
    let node_id = scope.root_node.as_str();
    let provider_thread_id = scope.provider_thread.as_str();
    let provider_turn_id = scope.provider_turn.as_str();
    let checkpoint_scope_id = scope.checkpoint_scope.as_str();
    let instance = scope.instance.as_str();

    if record_id(thread) != Some(thread_id)
        || !has_null(thread, "archivedAt")
        || !has_null(thread, "deletedAt")
        || field(thread, "providerInstanceId") != Some(instance)
        || field(thread, "activeProviderThreadId") != Some(provider_thread_id)
        || ![attempt_id, checkpoint_scope_id].into_iter().all(entity)
        || !timestamp(completed_at.as_str())
        || !snapshot.subagents.is_empty()
        || !snapshot.runtime_requests.is_empty()
        || !snapshot.context_handoffs.is_empty()
        || !snapshot.context_transfers.is_empty()
        || (!interrupted && terminal.body.contains_key("reason"))
        || (interrupted
            && (scope.driver != "acp"
                || terminal.str_field("threadDisposition") != Some("reusable")))
    {
        return Err(invalid(
            "thread or terminal is outside ordinary root completion",
        ));
    }
    let run = unique(&snapshot.runs, run_id)?;
    let ordinal = number(run, "ordinal").ok_or_else(|| invalid("invalid root run ordinal"))?;
    if let Outcome::Interrupted(kind) = outcome {
        let allowed = match kind {
            InterruptResultScope::Legacy(InterruptResultBinding::Ordinary) => true,
            InterruptResultScope::Legacy(InterruptResultBinding::GeneratedSecond) => {
                instance == crate::services::orch_engine::project_preview::PREVIEW_INSTANCE
            }
            InterruptResultScope::Legacy(InterruptResultBinding::WireSecond) => {
                kind.matches_scope(&scope)
            }
            InterruptResultScope::BoundSecond(_) => {
                kind.matches_context(snapshot, &scope, terminal)
            }
        };
        if u64::try_from(ordinal).ok() != Some(kind.ordinal()) || !allowed {
            return Err(invalid(match kind {
                InterruptResultScope::Legacy(InterruptResultBinding::Ordinary) => {
                    "interrupted root is outside the first-run fixture"
                }
                InterruptResultScope::Legacy(InterruptResultBinding::GeneratedSecond) => {
                    "interrupted root is outside the generated second fixture"
                }
                InterruptResultScope::Legacy(InterruptResultBinding::WireSecond) => {
                    "interrupted root is outside the wire second fixture"
                }
                InterruptResultScope::BoundSecond(_) => {
                    "interrupted root is outside the bound second scope"
                }
            }));
        }
    }
    let attempt = unique(&snapshot.attempts, attempt_id)?;
    let node = unique(&snapshot.nodes, node_id)?;
    let provider_thread = unique(&snapshot.provider_threads, provider_thread_id)?;
    let provider_turn = unique(&snapshot.provider_turns, provider_turn_id)?;
    let checkpoint_scope = unique(&snapshot.checkpoint_scopes, checkpoint_scope_id)?;

    if !matches_fields(
        run,
        &[
            ("threadId", thread_id),
            ("providerInstanceId", instance),
            ("providerThreadId", provider_thread_id),
            ("activeAttemptId", attempt_id),
            ("rootNodeId", node_id),
            ("status", "running"),
        ],
    ) || !required_fields(
        run,
        &[
            "id",
            "threadId",
            "ordinal",
            "providerInstanceId",
            "modelSelection",
            "providerThreadId",
            "userMessageId",
            "rootNodeId",
            "activeAttemptId",
            "status",
            "requestedAt",
            "startedAt",
            "completedAt",
            "checkpointId",
            "contextHandoffId",
        ],
    ) || !has_null(run, "completedAt")
        || !has_null(run, "contextHandoffId")
        || run.get("delegatedTaskId").is_some()
        || !field(run, "userMessageId").is_some_and(entity)
        || !field(run, "requestedAt").is_some_and(timestamp)
        || !field(run, "startedAt").is_some_and(timestamp)
        || run
            .get("modelSelection")
            .and_then(|model| field(model, "instanceId"))
            != Some(instance)
    {
        return Err(invalid("run is not the current ordinary running root"));
    }

    if !matches_fields(
        attempt,
        &[
            ("runId", run_id),
            ("rootNodeId", node_id),
            ("providerInstanceId", instance),
            ("providerThreadId", provider_thread_id),
            ("status", "running"),
            ("reason", "initial"),
        ],
    ) || number(attempt, "attemptOrdinal") != Some(1)
        // The original ordinary ACP root keeps these optional backrefs null;
        // ownership is established by the scoped provider-turn row below.
        || !(has_null(attempt, "providerTurnId") || field(attempt, "providerTurnId") == Some(provider_turn_id))
        || !(has_null(node, "providerTurnId") || field(node, "providerTurnId") == Some(provider_turn_id))
        || !has_null(attempt, "completedAt")
        || !field(attempt, "startedAt").is_some_and(timestamp)
        || !matches_fields(
            node,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("rootNodeId", node_id),
                ("providerThreadId", provider_thread_id),
                    ("kind", "root_turn"),
                ("status", "running"),
            ],
        )
        || !required_fields(node, &["nativeItemRef", "checkpointScopeId"])
        || node.get("countsForRun").and_then(Value::as_bool) != Some(true)
        || !["parentNodeId", "runtimeRequestId", "completedAt"]
            .into_iter()
            .all(|key| has_null(node, key))
        || node
            .get("checkpointScopeId")
            .is_none_or(|value| !value.is_null() && value.as_str() != Some(checkpoint_scope_id))
        || !field(node, "startedAt").is_some_and(timestamp)
    {
        return Err(invalid(
            "attempt or root node is not bound to the running root turn",
        ));
    }

    if !matches_fields(
        provider_thread,
        &[
            ("appThreadId", thread_id),
            ("driver", scope.driver),
            ("providerInstanceId", instance),
            ("status", "active"),
        ],
    ) || !required_fields(
        provider_thread,
        &[
            "id",
            "driver",
            "providerInstanceId",
            "providerSessionId",
            "appThreadId",
            "ownerNodeId",
            "nativeThreadRef",
            "nativeConversationHeadRef",
            "status",
            "firstRunOrdinal",
            "lastRunOrdinal",
            "handoffIds",
            "forkedFrom",
            "createdAt",
            "updatedAt",
        ],
    ) || provider_thread
        .get("ownerNodeId")
        .is_none_or(|owner| !owner.is_null() && owner.as_str() != Some(node_id))
        || !field(provider_thread, "providerSessionId").is_some_and(entity)
        || !field(provider_thread, "createdAt").is_some_and(timestamp)
        || !field(provider_thread, "updatedAt").is_some_and(timestamp)
        || number(provider_thread, "lastRunOrdinal") != Some(ordinal)
        || number(provider_thread, "firstRunOrdinal")
            .is_none_or(|first| first < 1 || first > ordinal)
        || !has_null(provider_thread, "forkedFrom")
        || !provider_thread.get("handoffIds").is_some_and(empty_array)
        || provider_thread
            .get("pendingBackgroundTasks")
            .is_some_and(|value| !empty_array(value))
        || !matches_fields(
            provider_turn,
            &[
                ("providerThreadId", provider_thread_id),
                ("nodeId", node_id),
                ("runAttemptId", attempt_id),
                ("status", status),
            ],
        )
        || !required_fields(provider_turn, &["nativeTurnRef"])
        || number(provider_turn, "ordinal").is_none_or(|ordinal| ordinal < 1)
        || provider_turn.get("promptDropped").is_some()
        || !field(provider_turn, "startedAt").is_some_and(timestamp)
        || !field(provider_turn, "completedAt").is_some_and(timestamp)
    {
        return Err(invalid(match outcome {
            Outcome::Completed | Outcome::Launch(_) => {
                "provider thread or already completed provider turn is not bound"
            }
            Outcome::Interrupted(_) => {
                "provider thread or already interrupted provider turn is not bound"
            }
        }));
    }

    if let Outcome::Interrupted(
        kind @ InterruptResultScope::Legacy(InterruptResultBinding::WireSecond),
    ) = outcome
    {
        let native_id = format!("wire-preview-native:{thread_id}");
        if !kind.matches_provider_refs(&scope, provider_thread, provider_turn)
            || field(attempt, "nativeThreadId") != Some(native_id.as_str())
            || number(provider_turn, "ordinal").and_then(|ordinal| u64::try_from(ordinal).ok())
                != Some(kind.ordinal())
            || !has_null(provider_thread, "ownerNodeId")
        {
            return Err(invalid("interrupted wire second root is not bound"));
        }
    }

    if !matches_fields(
        checkpoint_scope,
        &[
            ("threadId", thread_id),
            ("runId", run_id),
            ("nodeId", node_id),
            ("providerThreadId", provider_thread_id),
            ("kind", "root_run"),
        ],
    ) || !has_null(checkpoint_scope, "parentScopeId")
        || !field(checkpoint_scope, "cwd").is_some_and(entity)
        || !field(checkpoint_scope, "createdAt").is_some_and(timestamp)
        || number(checkpoint_scope, "ordinalWithinParent").is_none_or(|ordinal| ordinal < 0)
        || checkpoint_scope
            .get("advancesAppRunCount")
            .and_then(Value::as_bool)
            != Some(true)
        || snapshot
            .nodes
            .iter()
            .any(|other| field(other, "runId") == Some(run_id) && record_id(other) != Some(node_id))
        || snapshot.turn_items.iter().any(|item| {
            field(item, "runId") == Some(run_id)
                && (!matches_fields(item, &[("threadId", thread_id), ("status", "completed")])
                    || match field(item, "type") {
                        Some("user_message" | "assistant_message") => false,
                        Some("run_interrupt_request") if interrupted => false,
                        Some("command_execution")
                            if matches!(outcome, Outcome::Launch(proof) if item == proof.preparation()) => false,
                        _ => true,
                    })
        })
        || (interrupted
            && snapshot
                .turn_items
                .iter()
                .filter(|item| {
                    field(item, "runId") == Some(run_id)
                        && field(item, "type") == Some("run_interrupt_request")
                })
                .count()
                != 1)
    {
        return Err(invalid(
            "checkpoint scope or dependent work is outside ordinary completion",
        ));
    }

    let normalize = match outcome {
        Outcome::Completed | Outcome::Launch(_) => normalize_completed_root_terminal,
        Outcome::Interrupted(_) => normalize_interrupted_root_terminal,
    };
    let no_ingest_events = normalize(
        TextBinding {
            thread: scope.thread,
            run: scope.run,
            node: scope.root_node,
            driver: scope.driver,
            instance: scope.instance,
            provider_thread: Some(scope.provider_thread),
            provider_turn: Some(scope.provider_turn),
        },
        source,
        terminal,
        ordinal,
        PendingNativeInputCounts {
            requests: 0,
            nodes: 0,
            turn_items: 0,
        },
    )?;
    if !no_ingest_events.is_empty() {
        return Err(invalid("root terminal still has ingestion events"));
    }

    // Validate the result before consuming event IDs. Its temporary ID is
    // replaced below using the pinned allocator order.
    let mut result = match outcome {
        Outcome::Completed | Outcome::Launch(_) => None,
        Outcome::Interrupted(kind) => {
            let input = InterruptResultInput {
                snapshot,
                scope,
                source,
                terminal,
                completed_at,
                event_id: EventId::new("interrupt-result-validation"),
            };
            Some(match kind {
                InterruptResultScope::Legacy(InterruptResultBinding::Ordinary) => {
                    plan_interrupt_result(input)?
                }
                InterruptResultScope::Legacy(InterruptResultBinding::GeneratedSecond) => {
                    plan_generated_second_interrupt_result(input)?
                }
                InterruptResultScope::Legacy(InterruptResultBinding::WireSecond) => {
                    plan_wire_second_interrupt_result(input)?
                }
                InterruptResultScope::BoundSecond(binding) => {
                    plan_bound_second_interrupt_result(input, binding)?
                }
            })
        }
    };

    let mut finalized_run = run.clone();
    finalized_run
        .as_object_mut()
        .ok_or_else(|| invalid("invalid root run record"))?
        .remove("delegatedCompletion");
    finalized_run["status"] = json!(status);
    finalized_run["completedAt"] = json!(completed_at);
    let mut finalized_attempt = attempt.clone();
    finalized_attempt["status"] = json!(status);
    finalized_attempt["completedAt"] = json!(completed_at);
    let mut finalized_node = node.clone();
    finalized_node["status"] = json!(status);
    finalized_node["completedAt"] = json!(completed_at);
    finalized_node["checkpointScopeId"] = json!(scope.checkpoint_scope);
    let mut finalized_provider_thread = provider_thread.clone();
    finalized_provider_thread["status"] = json!("idle");
    finalized_provider_thread["updatedAt"] = json!(completed_at);

    // Allocation order and event order differ in the pinned service.
    let kinds = [
        "run.updated",
        "node.updated",
        "provider-thread.updated",
        "run-attempt.updated",
    ]
    .map(EventKind::parse);
    let [
        Some(run_kind),
        Some(node_kind),
        Some(provider_thread_kind),
        Some(attempt_kind),
    ] = kinds
    else {
        return Err(invalid("root completion event kind is not registered"));
    };
    let run_event_id = ids.next_event_id();
    let node_event_id = ids.next_event_id();
    let provider_thread_event_id = ids.next_event_id();
    let attempt_event_id = ids.next_event_id();
    if let Some(result) = &mut result {
        result.base.id = ids.next_event_id();
    }
    let base = |id: EventId| {
        let mut base = EventBase::server(id, scope.thread.clone(), completed_at.clone());
        base.provider_instance_id = Some(scope.instance.clone());
        base
    };
    let scoped = |id| {
        base(id)
            .with_run(scope.run.clone())
            .with_node(scope.root_node.clone())
    };
    Ok(RootRunPlan {
        attempt: DomainEvent::new(scoped(attempt_event_id), attempt_kind, finalized_attempt),
        result,
        run: DomainEvent::new(scoped(run_event_id), run_kind, finalized_run),
        node: DomainEvent::new(scoped(node_event_id), node_kind, finalized_node),
        provider_thread: DomainEvent::new(
            base(provider_thread_event_id),
            provider_thread_kind,
            finalized_provider_thread,
        ),
        checkpoint: CheckpointCaptureIntent {
            id: EffectId::new(format!("effect:checkpoint.capture:{run_id}")),
            command_id: CommandId::new(format!("command:effect:checkpoint.capture:{run_id}")),
            thread_id: scope.thread.clone(),
            request: json!({"type":"checkpoint.capture", "runId":scope.run, "scopeId":scope.checkpoint_scope}),
        },
    })
}

fn unique<'a>(records: &'a [Value], id: &str) -> Decoded<&'a Value> {
    let mut matching = records.iter().filter(|row| record_id(row) == Some(id));
    let row = matching
        .next()
        .ok_or_else(|| invalid("missing root completion record"))?;
    if matching.next().is_some() {
        return Err(invalid("duplicate root completion record"));
    }
    Ok(row)
}

fn number(record: &Value, key: &str) -> Option<i64> {
    record.get(key).and_then(Value::as_i64)
}

fn matches_fields(record: &Value, expected: &[(&str, &str)]) -> bool {
    expected
        .iter()
        .all(|(key, value)| field(record, key) == Some(*value))
}

fn required_fields(record: &Value, required: &[&str]) -> bool {
    required.iter().all(|key| record.get(key).is_some())
}

fn has_null(record: &Value, key: &str) -> bool {
    record.get(key).is_some_and(Value::is_null)
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn entity(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

fn timestamp(value: &str) -> bool {
    value.ends_with('Z') && value.parse::<jiff::Timestamp>().is_ok()
}

fn invalid(message: &str) -> Invalid {
    Invalid(message.to_owned())
}
