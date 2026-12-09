//! The 50 domain events the thread aggregate's log holds.
//!
//! Ported from `OrchestrationV2DomainEvent` (`packages/contracts/src/
//! orchestrationV2.ts` line 2302): 26 union members over 50 `type` strings,
//! every one of them `...OrchestrationV2EventBase.fields` plus a `type` and a
//! `payload`. The base is the same eight fields each time, so this file types
//! the base and the `type`, and keeps the payload as the record object the
//! original puts there. `command.rs` explains why a payload is not a Rust
//! struct; the same reasoning applies here, and the node check
//! (`tools/verify-orch-core.mjs`) decodes each pinned payload with the
//! original schema, which a Rust mirror could not.
//!
//! One member carries 24 `thread.*` strings over the same `AppThread`
//! payload. [`EventKind`] is therefore a flat enum over all 50 strings, with
//! [`EventKind::record`] naming the collection each one writes to, which is
//! what the fold in `projector.rs` needs.

use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::errors::{Decoded, Invalid};
use super::ids::{
    CommandId, EventId, NodeId, ProviderInstanceId, RawEventId, RunId, ThreadId, Timestamp,
};

const EVENT_CATALOG: &str = include_str!("events.tsv");

/// The eight fields every domain event carries (`OrchestrationV2EventBase`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EventBase {
    pub id: EventId,
    pub thread_id: ThreadId,
    pub run_id: Option<RunId>,
    pub node_id: Option<NodeId>,
    /// `ProviderDriverKind` is a branded slug, not a closed enum
    /// (`packages/contracts/src/providerInstance.ts` line 17).
    pub driver: Option<String>,
    pub provider_instance_id: Option<ProviderInstanceId>,
    /// Set when a provider raised the event, which the log stores as
    /// `actor_kind = 'provider'`.
    pub raw_event_id: Option<RawEventId>,
    pub occurred_at: Timestamp,
}

impl EventBase {
    /// The least an engine-raised event needs.
    pub fn server(id: EventId, thread_id: ThreadId, occurred_at: Timestamp) -> Self {
        Self {
            id,
            thread_id,
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at,
        }
    }

    pub fn with_run(mut self, run_id: RunId) -> Self {
        self.run_id = Some(run_id);
        self
    }

    pub fn with_node(mut self, node_id: NodeId) -> Self {
        self.node_id = Some(node_id);
        self
    }

    pub fn with_provider(mut self, driver: impl Into<String>, id: ProviderInstanceId) -> Self {
        self.driver = Some(driver.into());
        self.provider_instance_id = Some(id);
        self
    }

    /// The instance alone, for an event the original stamps without a driver.
    pub fn with_provider_instance(mut self, id: ProviderInstanceId) -> Self {
        self.provider_instance_id = Some(id);
        self
    }

    pub fn with_raw_event(mut self, id: RawEventId) -> Self {
        self.raw_event_id = Some(id);
        self
    }
}

/// Which of the projection's collections an event writes to, and how.
///
/// Read off `ProjectionStore.ts::applyToProjection` (line 1067). An event that
/// replaces a record upserts it by `id`; the five that patch one name the
/// field they key on in the payload.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecordTarget {
    /// Replaces `projection.thread` with the payload.
    Thread,
    /// `thread.pull-request-link-updated`: merges a link into the thread.
    ThreadPullRequestLink,
    /// `thread.visit-recorded`: merges visit counters into the thread.
    ThreadVisit,
    Runs,
    /// `run.background-work-cancelled` and `run.output-submitted`: patch the
    /// run the payload's `runId` names.
    RunPatch,
    Attempts,
    Nodes,
    Subagents,
    ProviderSessions,
    /// `provider-session.detached`: removes the session the payload names.
    ProviderSessionRemoved,
    ProviderThreads,
    ProviderTurns,
    RuntimeRequests,
    Messages,
    TurnItems,
    Plans,
    CheckpointScopes,
    Checkpoints,
    ContextHandoffs,
    ContextTransfers,
    /// `checkpoint.rollback-requested`, which the original's fold returns
    /// unchanged: the request lives in the outbox, not the projection.
    None,
}

/// Whether an event keeps the orchestrator's activity timestamp.
///
/// `applyToProjection` has three groups for the thread events: most set
/// `updatedAt` to the event's `occurredAt`, the reordering and refresh events
/// take the payload's own `updatedAt`, and `thread.visited` /
/// `thread.marked-unread` leave both alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Freshness {
    /// `updatedAt` becomes the event's `occurredAt`.
    Event,
    /// `updatedAt` becomes the payload's own.
    Payload,
    /// Neither `updatedAt` moves.
    Keep,
}

/// One of the 50 `type` strings.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct EventKind(&'static str);

impl EventKind {
    /// The kind for a `type` string the original declares, or `None`.
    pub fn parse(tag: &str) -> Option<Self> {
        kinds().iter().find(|kind| kind.0 == tag).copied()
    }

    pub fn as_str(self) -> &'static str {
        self.0
    }

    /// Where the fold puts this event's payload.
    pub fn record(self) -> RecordTarget {
        match self.0 {
            "thread.pull-request-link-updated" => RecordTarget::ThreadPullRequestLink,
            "thread.visit-recorded" => RecordTarget::ThreadVisit,
            tag if tag.starts_with("thread.") => RecordTarget::Thread,
            "run.created" | "run.updated" => RecordTarget::Runs,
            "run.background-work-cancelled" | "run.output-submitted" => RecordTarget::RunPatch,
            "run-attempt.created" | "run-attempt.updated" => RecordTarget::Attempts,
            "node.updated" => RecordTarget::Nodes,
            "subagent.updated" => RecordTarget::Subagents,
            "provider-session.attached" | "provider-session.updated" => {
                RecordTarget::ProviderSessions
            }
            "provider-session.detached" => RecordTarget::ProviderSessionRemoved,
            "provider-thread.updated" => RecordTarget::ProviderThreads,
            "provider-turn.updated" => RecordTarget::ProviderTurns,
            "runtime-request.updated" => RecordTarget::RuntimeRequests,
            "message.updated" => RecordTarget::Messages,
            "turn-item.updated" => RecordTarget::TurnItems,
            "plan.updated" => RecordTarget::Plans,
            "checkpoint-scope.created" => RecordTarget::CheckpointScopes,
            "checkpoint.captured" => RecordTarget::Checkpoints,
            "context-handoff.updated" => RecordTarget::ContextHandoffs,
            "context-transfer.created" | "context-transfer.updated" => {
                RecordTarget::ContextTransfers
            }
            "checkpoint.rollback-requested" => RecordTarget::None,
            tag => unreachable!("event kind `{tag}` has no record target"),
        }
    }

    /// Which `updatedAt` this event leaves on the projection.
    pub fn freshness(self) -> Freshness {
        match self.0 {
            "thread.active-reordered"
            | "thread.tags-updated"
            | "thread.tool-overrides-updated"
            | "thread.pull-request-synced"
            | "thread.issue-synced" => Freshness::Payload,
            "thread.visited"
            | "thread.marked-unread"
            | "thread.visit-recorded"
            | "thread.pull-request-link-updated" => Freshness::Keep,
            _ => Freshness::Event,
        }
    }

    /// Whether this event's payload field keys a run patch rather than a
    /// record id.
    pub fn patch_field(self) -> Option<&'static str> {
        match self.0 {
            "run.background-work-cancelled" => Some("restartCancelledBackgroundWork"),
            "run.output-submitted" => Some("output"),
            _ => None,
        }
    }
}

/// The 50 declared `type` strings, in the order the original's union lists
/// them. Generated by `tools/orch-core-capture-catalog.mjs`.
pub fn kinds() -> &'static [EventKind] {
    static KINDS: LazyLock<Vec<EventKind>> = LazyLock::new(|| {
        EVENT_CATALOG
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .map(|line| EventKind(line.split('\t').next().unwrap_or(line)))
            .collect()
    });
    &KINDS
}

/// One domain event: base, kind and the original's payload record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DomainEvent {
    pub base: EventBase,
    pub kind: EventKind,
    pub payload: Value,
}

impl DomainEvent {
    pub fn new(base: EventBase, kind: EventKind, payload: Value) -> Self {
        Self {
            base,
            kind,
            payload,
        }
    }

    pub fn thread_id(&self) -> &ThreadId {
        &self.base.thread_id
    }

    /// The event as the wire and the log carry it.
    pub fn to_wire(&self) -> Value {
        let base = &self.base;
        let mut event = Map::new();
        event.insert("id".to_owned(), json!(base.id));
        event.insert("threadId".to_owned(), json!(base.thread_id));
        // The original leaves an absent optional out rather than writing null,
        // which matters under `onExcessProperty: "error"` only for `type`, but
        // keeps a pinned fixture byte-comparable.
        if let Some(run_id) = &base.run_id {
            event.insert("runId".to_owned(), json!(run_id));
        }
        if let Some(node_id) = &base.node_id {
            event.insert("nodeId".to_owned(), json!(node_id));
        }
        if let Some(driver) = &base.driver {
            event.insert("driver".to_owned(), json!(driver));
        }
        if let Some(instance) = &base.provider_instance_id {
            event.insert("providerInstanceId".to_owned(), json!(instance));
        }
        if let Some(raw) = &base.raw_event_id {
            event.insert("rawEventId".to_owned(), json!(raw));
        }
        event.insert("occurredAt".to_owned(), json!(base.occurred_at));
        event.insert("type".to_owned(), json!(self.kind.as_str()));
        event.insert("payload".to_owned(), self.payload.clone());
        Value::Object(event)
    }

    /// An event read back from the log. Strict: an unknown `type` and a
    /// missing base field are both refused, so a row this build cannot fold
    /// is never folded as something else.
    pub fn decode(value: &Value) -> Decoded<Self> {
        let Some(object) = value.as_object() else {
            return Err(Invalid("a domain event is an object".to_owned()));
        };
        let tag = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Invalid("a domain event has a string `type`".to_owned()))?;
        let kind = EventKind::parse(tag)
            .ok_or_else(|| Invalid(format!("unknown orchestration event type `{tag}`")))?;
        let text = |name: &str| {
            object
                .get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        };
        let base = EventBase {
            id: EventId::new(
                text("id").ok_or_else(|| Invalid(format!("`{tag}` wants a non-empty `id`")))?,
            ),
            thread_id: ThreadId::new(
                text("threadId")
                    .ok_or_else(|| Invalid(format!("`{tag}` wants a non-empty `threadId`")))?,
            ),
            run_id: text("runId").map(RunId::new),
            node_id: text("nodeId").map(NodeId::new),
            driver: text("driver").map(str::to_owned),
            provider_instance_id: text("providerInstanceId").map(ProviderInstanceId::new),
            raw_event_id: text("rawEventId").map(RawEventId::new),
            occurred_at: Timestamp::new(
                text("occurredAt")
                    .ok_or_else(|| Invalid(format!("`{tag}` wants an `occurredAt`")))?,
            ),
        };
        let payload = object
            .get("payload")
            .cloned()
            .ok_or_else(|| Invalid(format!("`{tag}` wants a `payload`")))?;
        Ok(Self {
            base,
            kind,
            payload,
        })
    }
}

/// An event as the log holds it: `OrchestrationV2StoredEvent`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoredEvent {
    pub sequence: u64,
    pub command_id: Option<CommandId>,
    pub event: DomainEvent,
}

impl StoredEvent {
    /// `commandId` is `Schema.NullOr`, not `Schema.optional`: the field is
    /// always there and a provider-raised event carries `null`. The base's
    /// own optionals are the other way round, so they are left out. Getting
    /// this backwards is invisible in Rust and fails the original schema,
    /// which is what `tools/verify-orch-core.mjs` pins.
    pub fn to_wire(&self) -> Value {
        let mut stored = Map::new();
        stored.insert("sequence".to_owned(), json!(self.sequence));
        stored.insert("commandId".to_owned(), json!(self.command_id));
        stored.insert("event".to_owned(), self.event.to_wire());
        Value::Object(stored)
    }
}

/// Which rows a replay wants. Mirrors `EventStore.ts`'s read options, and is
/// what `Store::read_events` takes.
#[derive(Clone, Default, Debug)]
pub struct EventQuery {
    pub after_sequence: u64,
    pub through_sequence: Option<u64>,
    pub thread_id: Option<ThreadId>,
    pub command_id: Option<CommandId>,
    pub event_type: Option<String>,
    pub limit: Option<u64>,
}
