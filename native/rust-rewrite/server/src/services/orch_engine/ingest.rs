//! Pure normalization of narrow assistant-text and ordinary terminal subsets.
//!
//! The pinned ProviderEventIngestor maps conversation messages directly and
//! strips special tool/file payloads from turn items. We only accept plain
//! assistant messages and assistant-message items, so no such rewrite is
//! needed here. The caller supplies a trusted session/run binding and provider
//! identity; validation and normalization do not write or activate anything.

use serde_json::{Map, Value};

use super::bound_acp_start::BoundAcpStart;
use super::errors::{Decoded, Invalid};
use super::event::{DomainEvent, EventBase, EventKind};
use super::ids::{
    EventId, NodeId, ProviderInstanceId, ProviderThreadId, ProviderTurnId, RawEventId,
    RunAttemptId, RunId, ThreadId, Timestamp,
};
use super::project_preview::PREVIEW_INSTANCE;
use super::provider::AdapterEvent;

/// An already resolved active provider binding. Do not construct this from
/// the event body; the caller is responsible for session and run freshness.
pub struct TextBinding<'a> {
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub node: &'a NodeId,
    pub driver: &'a str,
    pub instance: &'a ProviderInstanceId,
    pub provider_thread: Option<&'a ProviderThreadId>,
    pub provider_turn: Option<&'a ProviderTurnId>,
}

pub fn normalize_assistant_text(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    event_id: EventId,
    raw_event_id: Option<RawEventId>,
    now: Timestamp,
) -> Decoded<DomainEvent> {
    if source != binding.instance
        || event.str_field("driver") != Some(binding.driver)
        || !slug(binding.driver)
        || !slug(source.as_str())
        || ![
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            event_id.as_str(),
        ]
        .into_iter()
        .all(entity)
        || raw_event_id.as_ref().is_some_and(|id| !entity(id.as_str()))
        || !date(now.as_str())
    {
        return Err(invalid("invalid assistant-text event binding"));
    }
    let (record_key, output_kind) = match event.kind.as_str() {
        "message.updated" => ("message", "message.updated"),
        "turn_item.updated" => ("turnItem", "turn-item.updated"),
        _ => return Err(invalid("unsupported assistant-text adapter event")),
    };
    let record = event
        .field(record_key)
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("invalid assistant-text event record"))?;
    if event.body.len() != 2
        || string(record, "threadId") != Some(binding.thread.as_str())
        || string(record, "runId") != Some(binding.run.as_str())
        || string(record, "nodeId") != Some(binding.node.as_str())
        || !string(record, "id").is_some_and(entity)
        || string(record, "text").is_none()
        || !record.get("streaming").is_some_and(Value::is_boolean)
        || !string(record, "updatedAt").is_some_and(date)
    {
        return Err(invalid("invalid or unscoped assistant-text record"));
    }
    let valid = if record_key == "message" {
        const ALLOWED: &[&str] = &[
            "id",
            "threadId",
            "runId",
            "nodeId",
            "role",
            "text",
            "attachments",
            "streaming",
            "createdAt",
            "updatedAt",
        ];
        fields_allowed(record, ALLOWED)
            && string(record, "role") == Some("assistant")
            && record.get("attachments").is_some_and(empty_array)
            && string(record, "createdAt").is_some_and(date)
    } else {
        plain_assistant_item(record, &binding)
    };
    if !valid {
        return Err(invalid("unsupported or malformed assistant-text record"));
    }
    let mut base = EventBase::server(event_id, binding.thread.clone(), now)
        .with_run(binding.run.clone())
        .with_node(binding.node.clone())
        .with_provider(binding.driver, source.clone());
    base.raw_event_id = raw_event_id;
    let kind = EventKind::parse(output_kind)
        .ok_or_else(|| invalid("assistant-text output event kind is not registered"))?;
    Ok(DomainEvent::new(base, kind, Value::Object(record.clone())))
}

/// Counts from the authoritative pending-native-input projection for this
/// exact thread and provider turn. The success-only slice cannot dismiss
/// pending requests, their nodes, or their turn items.
pub struct PendingNativeInputCounts {
    pub requests: usize,
    pub nodes: usize,
    pub turn_items: usize,
}

/// Expected root attempt and provider-native references, resolved from trusted
/// state. Absent native IDs require null native-turn ref / omitted native-thread
/// ref, rather than accepting whatever a fixture happens to send.
pub struct ProviderTurnUpdateScope<'a> {
    pub attempt: &'a RunAttemptId,
    pub ordinal: i64,
    pub native_turn_id: Option<&'a str>,
    pub native_thread_id: Option<&'a str>,
    pub pending: PendingNativeInputCounts,
}

pub struct ProviderTurnEventStamp {
    pub event_id: EventId,
    pub raw_event_id: Option<RawEventId>,
    pub occurred_at: Timestamp,
}

/// The pinned ProviderEventIngestor preserves the provider-turn record as the
/// payload of a provider-turn.updated domain event. A completed provider turn
/// with pending native input needs preceding dismissal events; this narrow
/// lane rejects it. This is distinct from the no-op completed turn.terminal
/// notification and does not settle the app run, write, or assert a SQL CAS.
/// The caller establishes root/current-attempt ownership and the pending counts.
pub fn normalize_completed_provider_turn(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::Completed,
    )
}

/// Preserve the adapter's explicit interrupted ACP provider-turn fact. This
/// does not treat a command acknowledgement as a terminal observation or
/// settle the application run.
pub fn normalize_interrupted_provider_turn(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::Interrupted,
    )
}

/// Initial running provider fact for one ordinary first root turn. This
/// preserves the adapter payload and does not create the attempt/node links
/// (those come from separate adapter facts), claim a lease, or start a turn.
pub fn normalize_running_provider_turn(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::Running,
    )
}

/// Exact ordinal-two normalization only for the private generated fixture.
/// Proven current attempt and the fresh claim still belong to the caller.
pub(super) fn normalize_running_generated_continuation(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    let thread = binding.thread.as_str();
    if binding.driver != "acp"
        || binding.instance.as_str() != PREVIEW_INSTANCE
        || binding
            .provider_thread
            .is_none_or(|id| id.as_str() != format!("fixture-project:provider-thread:{thread}"))
        || scope.native_thread_id != Some(thread)
        || scope.native_turn_id != binding.provider_turn.map(ProviderTurnId::as_str)
        || scope.native_turn_id.is_none()
        || stamp.raw_event_id.is_some()
    {
        return Err(invalid(
            "provider turn is outside the generated continuation fixture",
        ));
    }
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::RunningContinuation,
    )
}

/// Exact second ordinary wire running observation in the isolated preview.
/// The live owner and scoped claim must already have been proven by the
/// caller. An application turn ID never supplies a native turn reference.
pub(super) fn normalize_running_wire_continuation(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    require_wire_continuation(&binding, event, &scope, &stamp)?;
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::RunningContinuation,
    )
}

/// Exact second ordinary wire completion in the isolated preview. The caller
/// binds this observation to the persisted running turn and validates the
/// separate reusable root terminal before committing settlement.
pub(super) fn normalize_completed_wire_continuation(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    require_wire_continuation(&binding, event, &scope, &stamp)?;
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::Completed,
    )
}

fn require_wire_continuation(
    binding: &TextBinding<'_>,
    event: &AdapterEvent,
    scope: &ProviderTurnUpdateScope<'_>,
    stamp: &ProviderTurnEventStamp,
) -> Decoded<()> {
    let thread = binding.thread.as_str();
    let attempt = scope.attempt.as_str();
    let canonical_uuid = |raw: &str| {
        uuid::Uuid::try_parse(raw).is_ok_and(|id| {
            id.get_variant() == uuid::Variant::RFC4122
                && id.get_version() == Some(uuid::Version::Random)
                && id.to_string() == raw
        })
    };
    let wrong_root = attempt
        .strip_prefix(&format!("fixture-project:attempt:{thread}:"))
        .is_none_or(|command| {
            !canonical_uuid(command)
                || binding.run.as_str() != format!("fixture-project:run:{thread}:{command}")
                || binding.node.as_str() != format!("fixture-project:root:{thread}:{command}")
        });
    let native_thread = format!("wire-preview-native:{thread}");
    let turn = format!("acp-text-turn:{attempt}:2");
    if scope.ordinal != 2
        || binding.driver != "acp"
        || binding.instance.as_str() != PREVIEW_INSTANCE
        || !canonical_uuid(thread)
        || wrong_root
        || binding.provider_thread.is_none_or(|id| {
            id.as_str() != format!("wire-acp:fixture-project:provider-session:{thread}")
        })
        || binding.provider_turn.map(ProviderTurnId::as_str) != Some(turn.as_str())
        || event.str_field("threadId") != Some(thread)
        || scope.native_thread_id != Some(native_thread.as_str())
        || scope.native_turn_id.is_some()
        || stamp.raw_event_id.is_some()
    {
        return Err(invalid(
            "provider turn is outside the wire continuation fixture",
        ));
    }
    Ok(())
}

/// Preserve the live bound second turn's Running observation. This is local
/// admission, not remote acceptance, durable lease settlement or activation.
pub(super) fn normalize_running_bound_acp_continuation(
    bound: &BoundAcpStart,
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    require_bound_acp_continuation(bound, &binding, source, event, &scope, &stamp)?;
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::RunningContinuation,
    )
}

/// Preserve the naturally completed provider observation for the same live
/// second turn. Its separate root terminal and the Running row still must be
/// validated by the caller before settlement; this performs no writes.
pub(super) fn normalize_completed_bound_acp_continuation(
    bound: &BoundAcpStart,
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    require_bound_acp_continuation(bound, &binding, source, event, &scope, &stamp)?;
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::Completed,
    )
}

/// Normalize the independently observed interrupted provider row for the
/// exact bound continuation. This does not acknowledge Stop or settle a run.
#[allow(dead_code, reason = "no bound second Stop settlement caller yet")]
pub(super) fn normalize_interrupted_bound_acp_continuation(
    bound: &BoundAcpStart,
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
) -> Decoded<DomainEvent> {
    require_bound_acp_continuation(bound, &binding, source, event, &scope, &stamp)?;
    normalize_ordinary_provider_turn(
        binding,
        source,
        event,
        scope,
        stamp,
        ProviderTurnPhase::Interrupted,
    )
}

fn require_bound_acp_continuation(
    bound: &BoundAcpStart,
    binding: &TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: &ProviderTurnUpdateScope<'_>,
    stamp: &ProviderTurnEventStamp,
) -> Decoded<()> {
    // Match the application ID emitted by the ACP worker; it must never
    // be reinterpreted as a provider-native turn identifier.
    let turn = format!("acp-text-turn:{}:2", scope.attempt.as_str());
    if scope.ordinal != 2
        || binding.driver != "acp"
        || binding.thread != bound.thread()
        || binding.instance != bound.instance()
        || source != bound.instance()
        || binding.provider_thread != Some(bound.provider_thread())
        || binding.provider_turn.map(ProviderTurnId::as_str) != Some(turn.as_str())
        || event.str_field("threadId") != Some(bound.thread().as_str())
        || scope.native_thread_id != Some(bound.native_session())
        || scope.native_turn_id.is_some()
        || stamp.raw_event_id.is_some()
    {
        return Err(invalid(
            "provider turn is outside the bound ACP continuation",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ProviderTurnPhase {
    Running,
    RunningContinuation,
    Completed,
    Interrupted,
}

fn normalize_ordinary_provider_turn(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    scope: ProviderTurnUpdateScope<'_>,
    stamp: ProviderTurnEventStamp,
    phase: ProviderTurnPhase,
) -> Decoded<DomainEvent> {
    let expected_status = match phase {
        ProviderTurnPhase::Running | ProviderTurnPhase::RunningContinuation => "running",
        ProviderTurnPhase::Completed => "completed",
        ProviderTurnPhase::Interrupted => "interrupted",
    };
    const ALLOWED_BODY: &[&str] = &[
        "driver",
        "threadId",
        "providerTurn",
        "retainedRuntimeRequestIds",
    ];
    const ALLOWED_TURN: &[&str] = &[
        "id",
        "providerThreadId",
        "nodeId",
        "runAttemptId",
        "nativeTurnRef",
        "nativeThreadRef",
        "ordinal",
        "status",
        "startedAt",
        "completedAt",
    ];
    let provider_thread = binding.provider_thread.map(|id| id.as_str());
    let provider_turn = binding.provider_turn.map(|id| id.as_str());
    if (matches!(phase, ProviderTurnPhase::Interrupted) && binding.driver != "acp")
        || source != binding.instance
        || event.str_field("driver") != Some(binding.driver)
        || !slug(binding.driver)
        || !slug(source.as_str())
        || ![
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            scope.attempt.as_str(),
            stamp.event_id.as_str(),
        ]
        .into_iter()
        .all(entity)
        || !provider_thread.is_some_and(entity)
        || !provider_turn.is_some_and(entity)
        || stamp
            .raw_event_id
            .as_ref()
            .is_some_and(|id| !entity(id.as_str()))
        || !(1..=9_007_199_254_740_991).contains(&scope.ordinal)
        || (matches!(phase, ProviderTurnPhase::Running) && scope.ordinal != 1)
        || (matches!(phase, ProviderTurnPhase::RunningContinuation) && scope.ordinal != 2)
    {
        return Err(invalid(
            "provider turn update is outside the bound root attempt",
        ));
    }
    if event.kind.as_str() != "provider_turn.updated"
        || !fields_allowed(&event.body, ALLOWED_BODY)
        || event
            .body
            .get("threadId")
            .is_some_and(|value| value.as_str() != Some(binding.thread.as_str()))
        || event
            .body
            .get("retainedRuntimeRequestIds")
            .is_some_and(|value| !empty_array(value))
    {
        return Err(invalid("unsupported provider-turn adapter update"));
    }
    let record = event
        .field("providerTurn")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("provider turn update lacks a record"))?;
    if !fields_allowed(record, ALLOWED_TURN)
        || string(record, "id") != provider_turn
        || string(record, "providerThreadId") != provider_thread
        || string(record, "nodeId") != Some(binding.node.as_str())
        || string(record, "runAttemptId") != Some(scope.attempt.as_str())
        || record.get("ordinal").and_then(Value::as_i64) != Some(scope.ordinal)
        || string(record, "status") != Some(expected_status)
        || !match scope.native_turn_id {
            Some(id) => matches_native_ref(record.get("nativeTurnRef"), binding.driver, id),
            None => record.get("nativeTurnRef").is_some_and(Value::is_null),
        }
        || !match scope.native_thread_id {
            Some(id) => matches_native_ref(record.get("nativeThreadRef"), binding.driver, id),
            None => !record.contains_key("nativeThreadRef"),
        }
    {
        return Err(invalid("malformed or unscoped provider-turn record"));
    }
    let utc = |value: &str| {
        value
            .ends_with('Z')
            .then(|| value.parse::<jiff::Timestamp>().ok())
            .flatten()
    };
    let started_at = string(record, "startedAt").and_then(utc);
    let occurred_at = utc(stamp.occurred_at.as_str());
    let valid_times = started_at
        .zip(occurred_at)
        .is_some_and(|(started, occurred)| match phase {
            ProviderTurnPhase::Running | ProviderTurnPhase::RunningContinuation => {
                started <= occurred && record.get("completedAt").is_some_and(Value::is_null)
            }
            ProviderTurnPhase::Completed | ProviderTurnPhase::Interrupted => {
                string(record, "completedAt")
                    .and_then(utc)
                    .is_some_and(|completed| started <= completed && completed <= occurred)
            }
        });
    if !valid_times {
        return Err(invalid(
            "provider-turn timestamps are malformed or out of order",
        ));
    }
    if scope.pending.requests != 0 || scope.pending.nodes != 0 || scope.pending.turn_items != 0 {
        return Err(invalid(
            "provider turn with pending native input is outside the ordinary fixture",
        ));
    }
    let kind = EventKind::parse("provider-turn.updated")
        .ok_or_else(|| invalid("provider-turn output event kind is not registered"))?;
    let mut base = EventBase::server(stamp.event_id, binding.thread.clone(), stamp.occurred_at)
        .with_run(binding.run.clone())
        .with_node(binding.node.clone())
        .with_provider(binding.driver, source.clone());
    base.raw_event_id = stamp.raw_event_id;
    Ok(DomainEvent::new(base, kind, Value::Object(record.clone())))
}

fn matches_native_ref(value: Option<&Value>, driver: &str, expected_id: &str) -> bool {
    entity(expected_id)
        && value.and_then(Value::as_object).is_some_and(|native| {
            native.len() == 3
                && string(native, "driver") == Some(driver)
                && string(native, "nativeId") == Some(expected_id)
                && string(native, "strength") == Some("strong")
        })
}

/// Validate the ordinary successful root-terminal branch of the pinned
/// ProviderEventIngestor. With no pending native inputs it normalizes to an
/// empty event batch. This is not the separate run/attempt/provider settlement.
/// The caller must establish that the binding owns the currently active root
/// attempt and that the counts come from the same guarded state.
pub fn normalize_completed_root_terminal(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    expected_run_ordinal: i64,
    pending: PendingNativeInputCounts,
) -> Decoded<Vec<DomainEvent>> {
    normalize_ordinary_root_terminal(
        binding,
        source,
        event,
        expected_run_ordinal,
        pending,
        RootTerminalPhase::Completed,
    )
}

/// Validate a separately observed interrupted ACP terminal with no native
/// inputs to dismiss. The empty event batch does not itself settle the run;
/// a separate settlement step uses the terminal's thread disposition.
pub fn normalize_interrupted_root_terminal(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    expected_run_ordinal: i64,
    pending: PendingNativeInputCounts,
) -> Decoded<Vec<DomainEvent>> {
    normalize_ordinary_root_terminal(
        binding,
        source,
        event,
        expected_run_ordinal,
        pending,
        RootTerminalPhase::Interrupted,
    )
}

#[derive(Clone, Copy)]
enum RootTerminalPhase {
    Completed,
    Interrupted,
}

fn normalize_ordinary_root_terminal(
    binding: TextBinding<'_>,
    source: &ProviderInstanceId,
    event: &AdapterEvent,
    expected_run_ordinal: i64,
    pending: PendingNativeInputCounts,
    phase: RootTerminalPhase,
) -> Decoded<Vec<DomainEvent>> {
    const MAX_INTERRUPT_REASON_BYTES: usize = 64 * 1024;
    let (status, malformed, dismissal) = match phase {
        RootTerminalPhase::Completed => (
            "completed",
            "unsupported or malformed completed root terminal",
            "completed root terminal needs native-input dismissal",
        ),
        RootTerminalPhase::Interrupted => (
            "interrupted",
            "unsupported or malformed interrupted root terminal",
            "interrupted root terminal needs native-input dismissal",
        ),
    };
    const ALLOWED: &[&str] = &[
        "driver",
        "providerThreadId",
        "providerTurnId",
        "runOrdinal",
        "status",
        "failure",
        "reason",
        "threadDisposition",
        "retainedRuntimeRequestIds",
    ];
    let provider_thread = binding.provider_thread.map(|id| id.as_str());
    let provider_turn = binding.provider_turn.map(|id| id.as_str());
    if (matches!(phase, RootTerminalPhase::Interrupted) && binding.driver != "acp")
        || source != binding.instance
        || event.str_field("driver") != Some(binding.driver)
        || !slug(binding.driver)
        || !slug(source.as_str())
        || ![
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
        ]
        .into_iter()
        .all(entity)
        || !provider_thread.is_some_and(entity)
        || !provider_turn.is_some_and(entity)
        || event.str_field("providerThreadId") != provider_thread
        || event.str_field("providerTurnId") != provider_turn
        || !(1..=9_007_199_254_740_991).contains(&expected_run_ordinal)
        || event.field("runOrdinal").and_then(Value::as_i64) != Some(expected_run_ordinal)
    {
        return Err(invalid("terminal event does not match the bound root turn"));
    }
    if event.kind.as_str() != "turn.terminal"
        || event.str_field("status") != Some(status)
        || !event.body.get("failure").is_some_and(Value::is_null)
        || !match phase {
            RootTerminalPhase::Completed => {
                event.str_field("threadDisposition") == Some("reusable")
            }
            RootTerminalPhase::Interrupted => matches!(
                event.str_field("threadDisposition"),
                Some("reusable" | "broken")
            ),
        }
        || !fields_allowed(&event.body, ALLOWED)
        || event.body.get("reason").is_some_and(|value| {
            !value.as_str().is_some_and(|reason| match phase {
                RootTerminalPhase::Completed => true,
                RootTerminalPhase::Interrupted => {
                    reason.len() <= MAX_INTERRUPT_REASON_BYTES
                        && !reason
                            .chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                }
            })
        })
        || event
            .body
            .get("retainedRuntimeRequestIds")
            .is_some_and(|value| !empty_array(value))
    {
        return Err(invalid(malformed));
    }
    if pending.requests != 0 || pending.nodes != 0 || pending.turn_items != 0 {
        return Err(invalid(dismissal));
    }
    Ok(Vec::new())
}

fn plain_assistant_item(record: &Map<String, Value>, binding: &TextBinding<'_>) -> bool {
    const ALLOWED: &[&str] = &[
        "id",
        "threadId",
        "runId",
        "nodeId",
        "providerThreadId",
        "providerTurnId",
        "nativeItemRef",
        "parentItemId",
        "ordinal",
        "status",
        "title",
        "startedAt",
        "completedAt",
        "updatedAt",
        "type",
        "phase",
        "messageId",
        "text",
        "attachments",
        "streaming",
    ];
    fields_allowed(record, ALLOWED)
        && string(record, "type") == Some("assistant_message")
        && matches_bound_id(record.get("providerThreadId"), binding.provider_thread.map(|id| id.as_str()))
        && matches_bound_id(record.get("providerTurnId"), binding.provider_turn.map(|id| id.as_str()))
        // Refs and child items have additional semantics outside this lane.
        && record.get("nativeItemRef").is_some_and(Value::is_null)
        && record.get("parentItemId").is_some_and(Value::is_null)
        && record.get("ordinal").and_then(Value::as_u64).is_some_and(|v| v <= 9_007_199_254_740_991)
        && matches!(
            string(record, "status"),
            Some("idle" | "pending" | "running" | "waiting" | "completed" | "failed" | "cancelled" | "interrupted")
        )
        && record.get("title").is_some_and(|v| v.is_null() || v.is_string())
        && ["startedAt", "completedAt"].into_iter().all(|key| {
            record.get(key).is_some_and(|v| v.is_null() || v.as_str().is_some_and(date))
        })
        && string(record, "messageId").is_some_and(entity)
        && record.get("phase").is_none_or(|v| matches!(v.as_str(), Some("commentary" | "partial_answer" | "final_answer")))
        && record.get("attachments").is_none_or(empty_array)
}

fn matches_bound_id(value: Option<&Value>, expected: Option<&str>) -> bool {
    match expected {
        Some(expected) => entity(expected) && value.and_then(Value::as_str) == Some(expected),
        None => value.is_some_and(Value::is_null),
    }
}

fn fields_allowed(record: &Map<String, Value>, allowed: &[&str]) -> bool {
    record.keys().all(|key| allowed.contains(&key.as_str()))
}

fn string<'a>(record: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn slug(value: &str) -> bool {
    value.len() <= 64
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn entity(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

fn date(value: &str) -> bool {
    value.ends_with('Z') && value.parse::<jiff::Timestamp>().is_ok()
}

fn invalid(message: &str) -> Invalid {
    Invalid(message.to_owned())
}

#[cfg(test)]
mod generated_continuation_tests {
    use super::*;

    #[test]
    fn second_running_fact_is_reserved_for_the_exact_generated_scope() {
        let thread = ThreadId::new("thread");
        let run = RunId::new("run-2");
        let node = NodeId::new("root-2");
        let attempt = RunAttemptId::new("attempt-2");
        let turn = ProviderTurnId::new("turn-2");
        let provider_thread = ProviderThreadId::new("fixture-project:provider-thread:thread");
        let generated = ProviderInstanceId::new(PREVIEW_INSTANCE);
        let wrong = ProviderInstanceId::new("different-acp");
        let now = "2026-12-07T04:00:00.000Z";
        let binding = |instance| TextBinding {
            thread: &thread,
            run: &run,
            node: &node,
            driver: "acp",
            instance,
            provider_thread: Some(&provider_thread),
            provider_turn: Some(&turn),
        };
        let scope = |ordinal, native_thread_id| ProviderTurnUpdateScope {
            attempt: &attempt,
            ordinal,
            native_turn_id: Some("turn-2"),
            native_thread_id,
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        };
        let stamp = || ProviderTurnEventStamp {
            event_id: EventId::new("observed-turn-2"),
            raw_event_id: None,
            occurred_at: Timestamp::new(now),
        };
        let frame = AdapterEvent::decode(&serde_json::json!({
            "type":"provider_turn.updated","driver":"acp","threadId":"thread",
            "providerTurn":{
                "id":"turn-2","providerThreadId":"fixture-project:provider-thread:thread",
                "nodeId":"root-2","runAttemptId":"attempt-2","ordinal":2,"status":"running",
                "nativeTurnRef":{"driver":"acp","nativeId":"turn-2","strength":"strong"},
                "nativeThreadRef":{"driver":"acp","nativeId":"thread","strength":"strong"},
                "startedAt":now,"completedAt":null
            }
        }))
        .unwrap();
        assert!(
            normalize_running_provider_turn(
                binding(&generated),
                &generated,
                &frame,
                scope(2, Some("thread")),
                stamp(),
            )
            .is_err()
        );
        let fact = normalize_running_generated_continuation(
            binding(&generated),
            &generated,
            &frame,
            scope(2, Some("thread")),
            stamp(),
        )
        .unwrap();
        assert_eq!(fact.payload["ordinal"], 2);
        for (instance, ordinal, native) in [
            (&wrong, 2, Some("thread")),
            (&generated, 1, Some("thread")),
            (&generated, 2, Some("other")),
            (&generated, 2, None),
        ] {
            assert!(
                normalize_running_generated_continuation(
                    binding(instance),
                    instance,
                    &frame,
                    scope(ordinal, native),
                    stamp(),
                )
                .is_err()
            );
        }
    }
}

#[cfg(test)]
mod wire_continuation_tests {
    use super::*;

    fn verify_exact_wire_scope(completed: bool) {
        const THREAD: &str = "00000000-0000-4000-8000-000000000001";
        const COMMAND: &str = "00000000-0000-4000-8000-000000000002";
        const NOW: &str = "2026-12-07T07:31:00.000Z";
        let thread = ThreadId::new(THREAD);
        let run = RunId::new(format!("fixture-project:run:{THREAD}:{COMMAND}"));
        let node = NodeId::new(format!("fixture-project:root:{THREAD}:{COMMAND}"));
        let attempt = RunAttemptId::new(format!("fixture-project:attempt:{THREAD}:{COMMAND}"));
        let provider_thread = ProviderThreadId::new(format!(
            "wire-acp:fixture-project:provider-session:{THREAD}"
        ));
        let turn = ProviderTurnId::new(format!("acp-text-turn:{}:2", attempt.as_str()));
        let native_thread = format!("wire-preview-native:{THREAD}");
        let instance = ProviderInstanceId::new(PREVIEW_INSTANCE);
        let mut payload = serde_json::json!({
            "type":"provider_turn.updated","driver":"acp","threadId":THREAD,
            "providerTurn":{
                "id":turn.as_str(),"providerThreadId":provider_thread.as_str(),
                "nodeId":node.as_str(),"runAttemptId":attempt.as_str(),"ordinal":2,"status":"running",
                "nativeTurnRef":null,
                "nativeThreadRef":{"driver":"acp","nativeId":native_thread,"strength":"strong"},
                "startedAt":NOW,"completedAt":null
            }
        });
        if completed {
            payload["providerTurn"]["status"] = serde_json::json!("completed");
            payload["providerTurn"]["completedAt"] = serde_json::json!(NOW);
        }
        let normalize =
            |payload: &Value, run: &RunId, ordinal: i64, native_turn_id: Option<&str>| {
                let normalize = if completed {
                    normalize_completed_wire_continuation
                } else {
                    normalize_running_wire_continuation
                };
                normalize(
                    TextBinding {
                        thread: &thread,
                        run,
                        node: &node,
                        driver: "acp",
                        instance: &instance,
                        provider_thread: Some(&provider_thread),
                        provider_turn: Some(&turn),
                    },
                    &instance,
                    &AdapterEvent::decode(payload).unwrap(),
                    ProviderTurnUpdateScope {
                        attempt: &attempt,
                        ordinal,
                        native_turn_id,
                        native_thread_id: Some(native_thread.as_str()),
                        pending: PendingNativeInputCounts {
                            requests: 0,
                            nodes: 0,
                            turn_items: 0,
                        },
                    },
                    ProviderTurnEventStamp {
                        event_id: EventId::new("wire-running"),
                        raw_event_id: None,
                        occurred_at: Timestamp::new(NOW),
                    },
                )
            };
        let fact = normalize(&payload, &run, 2, None).unwrap();
        assert_eq!(fact.payload, payload["providerTurn"]);
        for pointer_value in [
            (
                "/providerTurn/id",
                serde_json::json!("acp-text-turn:other:2"),
            ),
            ("/providerTurn/ordinal", serde_json::json!(1)),
            (
                "/providerTurn/nativeThreadRef/nativeId",
                serde_json::json!(THREAD),
            ),
            (
                "/providerTurn/nativeThreadRef/strength",
                serde_json::json!("weak"),
            ),
            (
                "/providerTurn/nativeTurnRef",
                serde_json::json!({"driver":"acp","nativeId":"forged","strength":"strong"}),
            ),
        ] {
            let (pointer, value) = pointer_value;
            let mut malformed = payload.clone();
            *malformed.pointer_mut(pointer).unwrap() = value;
            assert!(normalize(&malformed, &run, 2, None).is_err(), "{pointer}");
        }
        let mut absent = payload.clone();
        absent["providerTurn"]
            .as_object_mut()
            .unwrap()
            .remove("nativeTurnRef");
        assert!(normalize(&absent, &run, 2, None).is_err());
        assert!(normalize(&payload, &RunId::new("another-run"), 2, None).is_err());
        assert!(normalize(&payload, &run, 2, Some("forged")).is_err());
        let mut first_ordinal = payload.clone();
        first_ordinal["providerTurn"]["ordinal"] = serde_json::json!(1);
        assert!(normalize(&first_ordinal, &run, 1, None).is_err());
        let mut wrong_time = payload.clone();
        wrong_time["providerTurn"]["completedAt"] = serde_json::json!("2026-12-07T07:31:01.000Z");
        assert!(normalize(&wrong_time, &run, 2, None).is_err());
    }

    #[test]
    fn wire_running_requires_the_exact_second_app_turn_without_native_turn_id() {
        verify_exact_wire_scope(false);
    }

    #[test]
    fn wire_completion_requires_the_exact_second_app_turn_without_native_turn_id() {
        verify_exact_wire_scope(true);
    }
}

#[cfg(all(test, unix))]
mod bound_acp_continuation_tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::services::orch_engine::ids::{ProjectId, ProviderSessionId};

    #[test]
    fn bound_second_observations_require_exact_peer_and_no_native_turn_id() {
        const NOW: &str = "2026-12-07T20:00:00.123456789Z";
        let thread = ThreadId::new("bound-thread");
        let run = RunId::new("bound-second-run");
        let node = NodeId::new("bound-second-root");
        let attempt = RunAttemptId::new("bound-second-attempt");
        let source = ProviderInstanceId::new("local-acp");
        let session = ProviderSessionId::new("bound-owner-session");
        let turn = ProviderTurnId::new(format!("acp-text-turn:{attempt}:2"));
        let bound = BoundAcpStart::capture(
            &ProjectId::new("bound-project"),
            &thread,
            &session,
            &source,
            Path::new("/owned-scratch/workspace"),
            &json!({
                "id":session,"driver":"acp","providerInstanceId":source,"status":"ready",
                "cwd":"/owned-scratch/workspace","model":null,"capabilities":{},
                "createdAt":NOW,"updatedAt":NOW,"lastError":null
            }),
            &json!({
                "id":"bound-provider-thread","driver":"acp","providerInstanceId":source,
                "providerSessionId":session,"appThreadId":thread,"ownerNodeId":null,
                "nativeThreadRef":{"driver":"acp","nativeId":"actual-peer-session","strength":"strong"},
                "nativeConversationHeadRef":null,"status":"idle","firstRunOrdinal":null,
                "lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,
                "contextUsage":null,"createdAt":NOW,"updatedAt":NOW
            }),
        )
        .unwrap();
        for status in ["running", "completed", "interrupted"] {
            let normalize = match status {
                "running" => normalize_running_bound_acp_continuation,
                "completed" => normalize_completed_bound_acp_continuation,
                _ => normalize_interrupted_bound_acp_continuation,
            };
            let payload = json!({
                "type":"provider_turn.updated","driver":"acp","threadId":thread,
                "providerTurn":{
                    "id":turn,"providerThreadId":bound.provider_thread(),"nodeId":node,
                    "runAttemptId":attempt,"ordinal":2,
                    "status":status,
                    "nativeTurnRef":null,
                    "nativeThreadRef":{"driver":"acp","nativeId":"actual-peer-session","strength":"strong"},
                    "startedAt":NOW,"completedAt":(status != "running").then_some(NOW)
                }
            });
            let try_fact =
                |input: &Value, emitter: &ProviderInstanceId, native: &str, pending: usize| {
                    normalize(
                        &bound,
                        TextBinding {
                            thread: &thread,
                            run: &run,
                            node: &node,
                            driver: "acp",
                            instance: &source,
                            provider_thread: Some(bound.provider_thread()),
                            provider_turn: Some(&turn),
                        },
                        emitter,
                        &AdapterEvent::decode(input).unwrap(),
                        ProviderTurnUpdateScope {
                            attempt: &attempt,
                            ordinal: 2,
                            native_turn_id: None,
                            native_thread_id: Some(native),
                            pending: PendingNativeInputCounts {
                                requests: pending,
                                nodes: 0,
                                turn_items: 0,
                            },
                        },
                        ProviderTurnEventStamp {
                            event_id: EventId::new("scoped-bound-turn"),
                            raw_event_id: None,
                            occurred_at: Timestamp::new(NOW),
                        },
                    )
                };
            let fact = try_fact(&payload, &source, "actual-peer-session", 0).unwrap();
            assert_eq!(fact.payload, payload["providerTurn"]);
            assert_eq!(fact.base.run_id.as_ref(), Some(&run));
            assert!(try_fact(&payload, &source, "wrong-peer", 0).is_err());
            assert!(try_fact(&payload, &source, "actual-peer-session", 1).is_err());
            assert!(
                try_fact(
                    &payload,
                    &ProviderInstanceId::new("wrong-provider"),
                    "actual-peer-session",
                    0
                )
                .is_err()
            );
            for (path, bad) in [
                ("/threadId", json!("other-thread")),
                (
                    "/providerTurn/id",
                    json!("acp-text-turn:bound-second-attempt:1"),
                ),
                ("/providerTurn/ordinal", json!(1)),
                ("/providerTurn/runAttemptId", json!("prior-attempt")),
                ("/providerTurn/nodeId", json!("other-root")),
                (
                    "/providerTurn/nativeThreadRef/nativeId",
                    json!("other-native"),
                ),
                (
                    "/providerTurn/nativeTurnRef",
                    json!({"driver":"acp","nativeId":"app-side", "strength":"strong"}),
                ),
                ("/providerTurn/status", json!("unknown")),
                (
                    "/providerTurn/status",
                    json!(if status == "interrupted" {
                        "completed"
                    } else {
                        "interrupted"
                    }),
                ),
            ] {
                let mut malformed = payload.clone();
                *malformed.pointer_mut(path).unwrap() = bad;
                assert!(
                    try_fact(&malformed, &source, "actual-peer-session", 0).is_err(),
                    "{path}"
                );
            }
        }
    }
}
