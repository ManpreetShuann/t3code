//! Pure planner for the interrupted result item of an ordinary ACP root run.

use serde_json::{Value, json};

use super::{
    bound_acp_start::BoundAcpStart,
    errors::{Decoded, Invalid},
    event::{DomainEvent, EventBase, EventKind},
    ids::{EventId, ProviderInstanceId, Timestamp},
    ingest::{PendingNativeInputCounts, TextBinding, normalize_interrupted_root_terminal},
    provider::AdapterEvent,
    run_completion::RootCompletionScope,
    state::{ThreadState, field, record_id},
};

const MAX_SAFE_ORDINAL: u64 = 9_007_199_254_740_991;
const MAX_REASON_BYTES: usize = 64 * 1024;
const STOPPED_BY_PROVIDER: &str = "Stopped by the provider";

pub struct InterruptResultInput<'a> {
    pub snapshot: &'a ThreadState,
    pub scope: RootCompletionScope<'a>,
    pub source: &'a ProviderInstanceId,
    pub terminal: &'a AdapterEvent,
    pub completed_at: &'a Timestamp,
    pub event_id: EventId,
}

/// Build the pinned result for one unpaired, projected interrupt request.
/// The caller supplies an authoritative snapshot taken after provider-turn
/// ingestion and before run settlement. This does not establish a durable
/// receipt, lease, or compare-and-swap, and never writes the result.
pub fn plan_interrupt_result(input: InterruptResultInput<'_>) -> Decoded<DomainEvent> {
    plan_interrupt_result_for(
        input,
        InterruptResultScope::Legacy(InterruptResultBinding::Ordinary),
    )
}

pub(super) fn plan_generated_second_interrupt_result(
    input: InterruptResultInput<'_>,
) -> Decoded<DomainEvent> {
    plan_interrupt_result_for(
        input,
        InterruptResultScope::Legacy(InterruptResultBinding::GeneratedSecond),
    )
}

/// The owning settlement path must prove the confirmed ordinal-two Stop and
/// its receipt independently. This test-only planner only checks bindings and
/// constructs the resulting item from an already interrupted provider record.
pub(super) fn plan_wire_second_interrupt_result(
    input: InterruptResultInput<'_>,
) -> Decoded<DomainEvent> {
    plan_interrupt_result_for(
        input,
        InterruptResultScope::Legacy(InterruptResultBinding::WireSecond),
    )
}

/// Isolated bound branch; the legacy write dispatcher cannot select this.
#[derive(Clone, Copy)]
pub(super) enum InterruptResultScope<'a> {
    Legacy(InterruptResultBinding),
    BoundSecond(&'a BoundAcpStart),
}

impl InterruptResultScope<'_> {
    pub(super) fn ordinal(self) -> u64 {
        match self {
            Self::Legacy(binding) => binding.ordinal(),
            Self::BoundSecond(_) => 2,
        }
    }

    pub(super) fn matches_scope(self, scope: &RootCompletionScope<'_>) -> bool {
        match self {
            Self::Legacy(binding) => binding.matches_scope(scope),
            Self::BoundSecond(bound) => {
                scope.driver == "acp"
                    && scope.thread == bound.thread()
                    && scope.instance == bound.instance()
                    && scope.provider_thread == bound.provider_thread()
                    && scope.provider_turn.as_str() == format!("acp-text-turn:{}:2", scope.attempt)
            }
        }
    }

    pub(super) fn matches_provider_refs(
        self,
        scope: &RootCompletionScope<'_>,
        provider_thread: &Value,
        provider_turn: &Value,
    ) -> bool {
        match self {
            Self::Legacy(binding) => {
                binding.matches_provider_refs(scope, provider_thread, provider_turn)
            }
            Self::BoundSecond(bound) => {
                let native = &bound.idle()["nativeThreadRef"];
                self.matches_scope(scope)
                    && provider_thread["providerSessionId"] == bound.session().as_str()
                    && provider_thread["nativeThreadRef"] == *native
                    && provider_thread["firstRunOrdinal"] == 1
                    && provider_thread["lastRunOrdinal"] == 2
                    && provider_turn["nativeThreadRef"] == *native
                    && provider_turn["ordinal"] == 2
                    && provider_turn.get("nativeTurnRef") == Some(&Value::Null)
            }
        }
    }

    pub(super) fn matches_context(
        self,
        snapshot: &ThreadState,
        scope: &RootCompletionScope<'_>,
        terminal: &AdapterEvent,
    ) -> bool {
        let Self::BoundSecond(bound) = self else {
            return true;
        };
        let Some(thread) = snapshot.thread.as_ref() else {
            return false;
        };
        let Ok(attempt) = unique(&snapshot.attempts, scope.attempt.as_str()) else {
            return false;
        };
        let Ok(checkpoint) = unique(&snapshot.checkpoint_scopes, scope.checkpoint_scope.as_str())
        else {
            return false;
        };
        self.matches_scope(scope)
            && field(thread, "projectId") == Some(bound.project().as_str())
            && field(attempt, "nativeThreadId") == Some(bound.native_session())
            && field(checkpoint, "cwd") == Some(bound.cwd())
            && checkpoint["ordinalWithinParent"] == 0
            && matches!(snapshot.provider_sessions.as_slice(), [ready] if ready == bound.ready())
            && terminal.str_field("threadDisposition") == Some("reusable")
            && !terminal.body.contains_key("reason")
            && matches!(snapshot.messages.as_slice(), [prompt] if prompt["role"] == "user")
            && matches!(snapshot.turn_items.as_slice(), [prompt, request]
                if prompt["type"] == "user_message" && request["type"] == "run_interrupt_request"
                    && prompt.get("messageId") == snapshot.messages[0].get("id"))
    }
}

pub(super) fn plan_bound_second_interrupt_result(
    input: InterruptResultInput<'_>,
    binding: &BoundAcpStart,
) -> Decoded<DomainEvent> {
    plan_interrupt_result_for(input, InterruptResultScope::BoundSecond(binding))
}

#[derive(Clone, Copy)]
pub(super) enum InterruptResultBinding {
    Ordinary,
    GeneratedSecond,
    WireSecond,
}

impl InterruptResultBinding {
    pub(super) fn ordinal(self) -> u64 {
        match self {
            Self::Ordinary => 1,
            Self::GeneratedSecond => 2,
            Self::WireSecond => 2,
        }
    }

    pub(super) fn matches_scope(self, scope: &RootCompletionScope<'_>) -> bool {
        match self {
            Self::Ordinary => true,
            Self::GeneratedSecond => {
                super::active_interrupt_claim_sqlite::exact_generated_interrupt_binding(
                    &TextBinding {
                        thread: scope.thread,
                        run: scope.run,
                        node: scope.root_node,
                        driver: scope.driver,
                        instance: scope.instance,
                        provider_thread: Some(scope.provider_thread),
                        provider_turn: Some(scope.provider_turn),
                    },
                    scope.attempt,
                )
            }
            Self::WireSecond => exact_wire_result_scope(scope),
        }
    }

    pub(super) fn matches_provider_refs(
        self,
        _scope: &RootCompletionScope<'_>,
        _provider_thread: &Value,
        _provider_turn: &Value,
    ) -> bool {
        match self {
            Self::Ordinary | Self::GeneratedSecond => true,
            Self::WireSecond => {
                let thread = _scope.thread.as_str();
                let native = json!({
                    "driver":"acp", "nativeId":format!("wire-preview-native:{thread}"),
                    "strength":"strong"
                });
                _provider_thread["providerSessionId"]
                    == format!("fixture-project:provider-session:{thread}")
                    && _provider_thread["nativeThreadRef"] == native
                    && _provider_thread["firstRunOrdinal"] == 1
                    && _provider_thread["lastRunOrdinal"] == 2
                    && _provider_turn["nativeThreadRef"] == native
                    && _provider_turn.get("nativeTurnRef") == Some(&Value::Null)
            }
        }
    }
}

fn exact_wire_result_scope(scope: &RootCompletionScope<'_>) -> bool {
    use uuid::{Uuid, Variant, Version};

    let canonical = |id: &str| {
        Uuid::try_parse(id).is_ok_and(|uuid| {
            uuid.get_variant() == Variant::RFC4122
                && uuid.get_version() == Some(Version::Random)
                && uuid.to_string() == id
        })
    };
    let thread = scope.thread.as_str();
    let Some(command) = scope
        .run
        .as_str()
        .strip_prefix(&format!("fixture-project:run:{thread}:"))
    else {
        return false;
    };
    canonical(thread)
        && canonical(command)
        && scope.driver == "acp"
        && scope.instance.as_str() == super::project_preview::PREVIEW_INSTANCE
        && scope.root_node.as_str() == format!("fixture-project:root:{thread}:{command}")
        && scope.attempt.as_str() == format!("fixture-project:attempt:{thread}:{command}")
        && scope.checkpoint_scope.as_str()
            == format!("fixture-project:checkpoint:{thread}:{command}")
        && scope.provider_thread.as_str()
            == format!("wire-acp:fixture-project:provider-session:{thread}")
        && scope.provider_turn.as_str() == format!("acp-text-turn:{}:2", scope.attempt)
}

fn plan_interrupt_result_for(
    input: InterruptResultInput<'_>,
    result_binding: InterruptResultScope<'_>,
) -> Decoded<DomainEvent> {
    let InterruptResultInput {
        snapshot,
        scope,
        source,
        terminal,
        completed_at,
        event_id,
    } = input;
    let thread_id = scope.thread.as_str();
    let run_id = scope.run.as_str();
    let attempt_id = scope.attempt.as_str();
    let node_id = scope.root_node.as_str();
    let provider_thread_id = scope.provider_thread.as_str();
    let provider_turn_id = scope.provider_turn.as_str();
    let instance = scope.instance.as_str();
    let checkpoint_scope_id = scope.checkpoint_scope.as_str();
    let completed = utc(completed_at.as_str()).ok_or_else(conflict)?;
    if !entity(event_id.as_str())
        || !entity(attempt_id)
        || !entity(checkpoint_scope_id)
        || !snapshot.runtime_requests.is_empty()
        || !snapshot.subagents.is_empty()
        || !snapshot.context_handoffs.is_empty()
        || !snapshot.context_transfers.is_empty()
        || snapshot.nodes.iter().any(|node| {
            field(node, "runId") == Some(run_id)
                && record_id(node) != Some(node_id)
                && pending(node)
        })
        || snapshot
            .turn_items
            .iter()
            .any(|item| field(item, "runId") == Some(run_id) && pending(item))
    {
        return Err(conflict());
    }
    let thread = snapshot.thread.as_ref().ok_or_else(conflict)?;
    let run = unique(&snapshot.runs, run_id)?;
    let attempt = unique(&snapshot.attempts, attempt_id)?;
    let root = unique(&snapshot.nodes, node_id)?;
    let provider_thread = unique(&snapshot.provider_threads, provider_thread_id)?;
    let provider_turn = unique(&snapshot.provider_turns, provider_turn_id)?;
    let run_ordinal = number(run, "ordinal").ok_or_else(conflict)?;
    let result_ordinal = run_ordinal
        .checked_mul(100)
        .and_then(|ordinal| ordinal.checked_add(98))
        .filter(|ordinal| *ordinal <= MAX_SAFE_ORDINAL)
        .ok_or_else(conflict)?;
    let binding = TextBinding {
        thread: scope.thread,
        run: scope.run,
        node: scope.root_node,
        instance: scope.instance,
        driver: scope.driver,
        provider_thread: Some(scope.provider_thread),
        provider_turn: Some(scope.provider_turn),
    };
    if (!matches!(
        result_binding,
        InterruptResultScope::Legacy(InterruptResultBinding::Ordinary)
    ) && run_ordinal != 2)
        || !result_binding.matches_scope(&scope)
        || !result_binding.matches_context(snapshot, &scope, terminal)
        || !result_binding.matches_provider_refs(&scope, provider_thread, provider_turn)
    {
        return Err(conflict());
    }
    normalize_interrupted_root_terminal(
        binding,
        source,
        terminal,
        i64::try_from(run_ordinal).map_err(|_| conflict())?,
        PendingNativeInputCounts {
            requests: 0,
            nodes: 0,
            turn_items: 0,
        },
    )?;

    if !matches_fields(
        thread,
        &[
            ("id", thread_id),
            ("providerInstanceId", instance),
            ("activeProviderThreadId", provider_thread_id),
        ],
    ) || !nulls(thread, &["archivedAt", "deletedAt"])
        || !matches_fields(
            run,
            &[
                ("threadId", thread_id),
                ("providerInstanceId", instance),
                ("providerThreadId", provider_thread_id),
                ("activeAttemptId", attempt_id),
                ("rootNodeId", node_id),
                ("status", "running"),
            ],
        )
        || !nulls(run, &["completedAt"])
        || run
            .get("delegatedTaskId")
            .is_some_and(|value| !value.is_null())
        || !matches_fields(
            attempt,
            &[
                ("runId", run_id),
                ("rootNodeId", node_id),
                ("providerInstanceId", instance),
                ("providerThreadId", provider_thread_id),
                ("status", "running"),
                ("reason", "initial"),
            ],
        )
        || number(attempt, "attemptOrdinal") != Some(1)
        || !nulls(attempt, &["completedAt"])
        || !turn_backref(attempt, provider_turn_id)
        || !matches_fields(
            root,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("rootNodeId", node_id),
                ("providerThreadId", provider_thread_id),
                ("kind", "root_turn"),
                ("status", "running"),
            ],
        )
        || root.get("countsForRun").and_then(Value::as_bool) != Some(true)
        || !nulls(root, &["parentNodeId", "runtimeRequestId", "completedAt"])
        || !turn_backref(root, provider_turn_id)
        || !(nulls(root, &["checkpointScopeId"])
            || field(root, "checkpointScopeId") == Some(checkpoint_scope_id))
        || !matches_fields(
            provider_thread,
            &[
                ("appThreadId", thread_id),
                ("providerInstanceId", instance),
                ("driver", scope.driver),
                ("status", "active"),
            ],
        )
        || !nulls(provider_thread, &["ownerNodeId"])
        || !provider_thread
            .get("pendingBackgroundTasks")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
        || !matches_fields(
            provider_turn,
            &[
                ("providerThreadId", provider_thread_id),
                ("nodeId", node_id),
                ("runAttemptId", attempt_id),
                ("status", "interrupted"),
            ],
        )
        || number(provider_turn, "ordinal") != Some(result_binding.ordinal())
        || (matches!(result_binding, InterruptResultScope::BoundSecond(_))
            && field(provider_turn, "completedAt") != Some(completed_at.as_str()))
    {
        return Err(conflict());
    }

    let encoded = encode_id_component(run_id);
    let request_id = format!("turn-item:run:{encoded}:signal:interrupt-request");
    let result_id = format!("turn-item:run:{encoded}:signal:interrupt-result");
    let request = unique(&snapshot.turn_items, &request_id)?;
    if snapshot
        .turn_items
        .iter()
        .any(|item| record_id(item) == Some(result_id.as_str()))
        || !matches_fields(
            request,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("nodeId", node_id),
                ("providerThreadId", provider_thread_id),
                ("providerTurnId", provider_turn_id),
                ("type", "run_interrupt_request"),
                ("status", "completed"),
                ("title", "Interrupt requested"),
            ],
        )
        || !request.as_object().is_some_and(|fields| fields.len() == 16)
        || !nulls(request, &["nativeItemRef", "parentItemId"])
        || number(request, "ordinal").is_none()
    {
        return Err(conflict());
    }
    let requested_value = field(request, "completedAt").ok_or_else(conflict)?;
    let requested = utc(requested_value).ok_or_else(conflict)?;
    let turn_start = field(provider_turn, "startedAt")
        .and_then(utc)
        .ok_or_else(conflict)?;
    let turn_end = field(provider_turn, "completedAt")
        .and_then(utc)
        .ok_or_else(conflict)?;
    if !matches_fields(
        request,
        &[
            ("startedAt", requested_value),
            ("updatedAt", requested_value),
        ],
    ) || !(turn_start <= requested && requested <= turn_end && turn_end <= completed)
    {
        return Err(conflict());
    }

    let request_reason = field(request, "message").ok_or_else(conflict)?;
    let reason = interrupt_reason(Some(request_reason), terminal.str_field("reason"))?;
    let mut base = EventBase::server(event_id, scope.thread.clone(), completed_at.clone())
        .with_run(scope.run.clone())
        .with_node(scope.root_node.clone());
    base.provider_instance_id = Some(scope.instance.clone());
    Ok(DomainEvent::new(
        base,
        EventKind::parse("turn-item.updated").expect("pinned interrupt event"),
        json!({
            "id": result_id,
            "threadId": scope.thread,
            "runId": scope.run,
            "nodeId": scope.root_node,
            "providerThreadId": scope.provider_thread,
            "providerTurnId": root["providerTurnId"],
            "nativeItemRef": null,
            "parentItemId": request_id,
            "ordinal": result_ordinal,
            "status": "interrupted",
            "title": "Interrupted",
            "startedAt": completed_at,
            "completedAt": completed_at,
            "updatedAt": completed_at,
            "type": "run_interrupt_result",
            "message": reason,
        }),
    ))
}

fn interrupt_reason<'a>(request: Option<&'a str>, terminal: Option<&'a str>) -> Decoded<&'a str> {
    let reason = request.or(terminal).unwrap_or(STOPPED_BY_PROVIDER);
    if reason.len() > MAX_REASON_BYTES
        || reason
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Err(conflict());
    }
    Ok(reason)
}

fn unique<'a>(records: &'a [Value], id: &str) -> Decoded<&'a Value> {
    let mut matching = records
        .iter()
        .filter(|record| record_id(record) == Some(id));
    let value = matching.next().ok_or_else(conflict)?;
    if matching.next().is_some() {
        return Err(conflict());
    }
    Ok(value)
}

fn matches_fields(record: &Value, expected: &[(&str, &str)]) -> bool {
    expected
        .iter()
        .all(|(key, value)| field(record, key) == Some(*value))
}

fn nulls(record: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| record.get(key) == Some(&Value::Null))
}

fn turn_backref(record: &Value, turn: &str) -> bool {
    nulls(record, &["providerTurnId"]) || field(record, "providerTurnId") == Some(turn)
}

fn pending(record: &Value) -> bool {
    matches!(
        field(record, "status"),
        Some("pending" | "running" | "waiting")
    )
}

fn number(record: &Value, key: &str) -> Option<u64> {
    record
        .get(key)?
        .as_u64()
        .filter(|ordinal| (1..=MAX_SAFE_ORDINAL).contains(ordinal))
}

fn utc(value: &str) -> Option<jiff::Timestamp> {
    if value.len() <= 35 && value.ends_with('Z') {
        value.parse().ok()
    } else {
        None
    }
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn encode_id_component(value: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            write!(&mut out, "%{byte:02X}").expect("writing to String cannot fail");
        }
    }
    out
}

fn conflict() -> Invalid {
    Invalid("unsupported, unpaired, or unscoped interrupted root result".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::ids::{
        CheckpointScopeId, NodeId, ProjectId, ProviderSessionId, ProviderTurnId, RunAttemptId,
        RunId, ThreadId,
    };

    #[test]
    fn resolves_the_pinned_reason_precedence_and_bounds() {
        assert_eq!(
            interrupt_reason(Some("Stopped by user"), Some("provider reason")).unwrap(),
            "Stopped by user"
        );
        assert_eq!(
            interrupt_reason(None, Some("provider reason")).unwrap(),
            "provider reason"
        );
        assert_eq!(
            interrupt_reason(None, None).unwrap(),
            "Stopped by the provider"
        );
        assert_eq!(interrupt_reason(Some(""), None).unwrap(), "");
        assert!(interrupt_reason(Some("bad\u{0}"), None).is_err());
        assert!(interrupt_reason(None, Some(&"a".repeat(64 * 1024 + 1))).is_err());
    }
    #[test]
    fn bound_second_result_accepts_only_its_actual_session_and_workspace() {
        use std::path::Path;
        const CW: &str = "/disposable-local/workspace";
        const NOW: &str = "2026-12-08T00:07:00.000Z";
        let project = ProjectId::new("project");
        let thread = ThreadId::new("thread");
        let run = RunId::new("run-two");
        let attempt = RunAttemptId::new("attempt-two");
        let node = NodeId::new("node-two");
        let checkpoint = CheckpointScopeId::new("checkpoint-two");
        let instance = ProviderInstanceId::new("actual-acp-instance");
        let session = ProviderSessionId::new("actual-session");
        let turn = ProviderTurnId::new("acp-text-turn:attempt-two:2");
        let ready = json!({"id":session,"driver":"acp","providerInstanceId":instance,"status":"ready",
            "cwd":CW,"model":null,"capabilities":{},"createdAt":NOW,"updatedAt":NOW,"lastError":null});
        let native = json!({"driver":"acp","nativeId":"actual-native","strength":"strong"});
        let idle = json!({"id":"actual-provider-thread","driver":"acp","providerInstanceId":instance,
            "providerSessionId":session,"appThreadId":thread,"ownerNodeId":null,"nativeThreadRef":native,
            "nativeConversationHeadRef":null,"status":"idle","firstRunOrdinal":null,"lastRunOrdinal":null,
            "handoffIds":[],"forkedFrom":null,"contextUsage":null,"createdAt":NOW,"updatedAt":NOW});
        let bound = BoundAcpStart::capture(
            &project,
            &thread,
            &session,
            &instance,
            Path::new(CW),
            &ready,
            &idle,
        )
        .unwrap();
        let provider_thread = bound.provider_thread();
        let scope = RootCompletionScope {
            thread: &thread,
            run: &run,
            attempt: &attempt,
            root_node: &node,
            provider_thread,
            provider_turn: &turn,
            checkpoint_scope: &checkpoint,
            instance: &instance,
            driver: "acp",
        };
        let at = Timestamp::new(NOW);
        let terminal = AdapterEvent::decode(&json!({"type":"turn.terminal","driver":"acp",
            "providerThreadId":provider_thread,"providerTurnId":turn,"runOrdinal":2,"status":"interrupted","failure":null,
            "threadDisposition":"reusable"})).unwrap();
        let request = json!({"id":"turn-item:run:run-two:signal:interrupt-request","threadId":thread,
            "runId":run,"nodeId":node,"providerThreadId":provider_thread,"providerTurnId":turn,"nativeItemRef":null,
            "parentItemId":null,"ordinal":297,"status":"completed","title":"Interrupt requested","startedAt":NOW,
            "completedAt":NOW,"updatedAt":NOW,"type":"run_interrupt_request","message":"Stopped by user"});
        let mut peer = idle;
        peer["status"] = json!("active");
        peer["firstRunOrdinal"] = json!(1);
        peer["lastRunOrdinal"] = json!(2);
        peer["pendingBackgroundTasks"] = json!([]);
        let snapshot = ThreadState {
            thread: Some(
                json!({"id":thread,"projectId":project,"providerInstanceId":instance,
                "activeProviderThreadId":provider_thread,"archivedAt":null,"deletedAt":null}),
            ),
            runs: vec![
                json!({"id":run,"threadId":thread,"providerInstanceId":instance,"providerThreadId":provider_thread,
                "activeAttemptId":attempt,"rootNodeId":node,"ordinal":2,"status":"running","completedAt":null}),
            ],
            attempts: vec![
                json!({"id":attempt,"runId":run,"rootNodeId":node,"providerInstanceId":instance,
                "providerThreadId":provider_thread,"nativeThreadId":"actual-native","attemptOrdinal":1,"status":"running",
                "reason":"initial","completedAt":null,"providerTurnId":null}),
            ],
            nodes: vec![
                json!({"id":node,"threadId":thread,"runId":run,"rootNodeId":node,"providerThreadId":provider_thread,
                "kind":"root_turn","status":"running","countsForRun":true,"parentNodeId":null,"runtimeRequestId":null,
                "completedAt":null,"providerTurnId":null,"checkpointScopeId":null}),
            ],
            provider_sessions: vec![ready],
            provider_threads: vec![peer],
            provider_turns: vec![
                json!({"id":turn,"providerThreadId":provider_thread,"nodeId":node,
                "runAttemptId":attempt,"ordinal":2,"status":"interrupted","nativeThreadRef":native,
                "nativeTurnRef":null,"startedAt":NOW,"completedAt":NOW}),
            ],
            checkpoint_scopes: vec![json!({"id":checkpoint,"cwd":CW,"ordinalWithinParent":0})],
            messages: vec![json!({"id":"message-two","role":"user"})],
            turn_items: vec![
                json!({"type":"user_message","messageId":"message-two"}),
                request,
            ],
            ..ThreadState::default()
        };
        let plan = |state: &ThreadState| {
            plan_bound_second_interrupt_result(
                InterruptResultInput {
                    snapshot: state,
                    scope,
                    source: &instance,
                    terminal: &terminal,
                    completed_at: &at,
                    event_id: EventId::new("second-interrupt-result-event"),
                },
                &bound,
            )
        };
        let result = plan(&snapshot).unwrap();
        assert_eq!(result.payload["ordinal"], 298);
        assert_eq!(result.payload["status"], "interrupted");
        assert_eq!(result.payload["message"], "Stopped by user");
        for (area, key, bad) in [
            ("peer", "providerSessionId", json!("other-session")),
            (
                "peer",
                "nativeThreadRef",
                json!({"driver":"acp","nativeId":"other-native","strength":"strong"}),
            ),
            ("turn", "ordinal", json!(1)),
            (
                "turn",
                "nativeTurnRef",
                json!({"driver":"acp","nativeId":"fabricated-native-turn","strength":"strong"}),
            ),
            ("checkpoint", "cwd", json!("/not-this-owned-workspace")),
            ("app", "projectId", json!("other-project")),
        ] {
            let mut crossed = snapshot.clone();
            let row = match area {
                "peer" => &mut crossed.provider_threads[0],
                "turn" => &mut crossed.provider_turns[0],
                "checkpoint" => &mut crossed.checkpoint_scopes[0],
                _ => crossed.thread.as_mut().unwrap(),
            };
            row[key] = bad;
            assert!(plan(&crossed).is_err(), "{area}/{key}");
        }
        assert!(
            !InterruptResultScope::Legacy(InterruptResultBinding::WireSecond).matches_scope(&scope)
        );
    }
}
