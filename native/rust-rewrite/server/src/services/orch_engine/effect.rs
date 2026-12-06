//! The 18 effects the outbox runs, and the split a process loss puts them in.
//!
//! Ported from `OrchestrationEffectRequestV2` (`orchestration-v2/
//! EffectOutbox.ts` line 36) and the two `satisfies` arrays below it
//! (lines 150 and 164). The arrays are the authoritative split: 11 effects are
//! re-enqueued after the server loses its process, and 7 are cancelled because
//! they only mean anything to a provider process that is gone.
//!
//! `effects.tsv` is generated from both by
//! `tools/orch-core-capture-catalog.mjs`, which also asserts that the two
//! arrays between them cover the union exactly. A nineteenth effect, or one
//! moved from one array to the other, therefore changes this file's data
//! without anybody editing it.

use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::errors::{Decoded, Invalid};
use super::ids::{CommandId, EffectId, ThreadId, Timestamp};

const EFFECT_CATALOG: &str = include_str!("effects.tsv");

/// What a restart does with an effect that was still unsettled.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Recovery {
    /// `REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS`: re-enqueued.
    ReplaySafe,
    /// `PROCESS_BOUND_EFFECT_TYPES`: cancelled.
    ProcessBound,
}

/// One of the 18 effect request `type` strings.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct EffectKind {
    tag: &'static str,
    recovery: Recovery,
}

impl EffectKind {
    pub fn parse(tag: &str) -> Option<Self> {
        kinds().iter().find(|kind| kind.tag == tag).copied()
    }

    pub fn as_str(self) -> &'static str {
        self.tag
    }

    pub fn recovery(self) -> Recovery {
        self.recovery
    }

    /// `replaySafe` of the plan's section 1.8.
    pub fn replay_safe(self) -> bool {
        self.recovery == Recovery::ReplaySafe
    }
}

/// Every declared effect request, in the original's order.
pub fn kinds() -> &'static [EffectKind] {
    static KINDS: LazyLock<Vec<EffectKind>> = LazyLock::new(|| {
        EFFECT_CATALOG
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .filter_map(|line| {
                let mut columns = line.split('\t');
                let tag = columns.next()?;
                let recovery = match columns.next()? {
                    "replay-safe" => Recovery::ReplaySafe,
                    _ => Recovery::ProcessBound,
                };
                Some(EffectKind { tag, recovery })
            })
            .collect()
    });
    &KINDS
}

/// One effect request: its kind and the arguments the original puts with it.
///
/// As with a command and an event, the arguments stay the original's own
/// object. The handler for each kind is a Stage-B slice's, and it reads the
/// fields it needs; nothing between here and there interprets them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EffectRequest {
    pub kind: EffectKind,
    pub arguments: Map<String, Value>,
}

impl EffectRequest {
    pub fn new(kind: EffectKind, arguments: Map<String, Value>) -> Self {
        Self { kind, arguments }
    }

    /// One of the four effects that take no arguments.
    pub fn bare(kind: EffectKind) -> Self {
        Self {
            kind,
            arguments: Map::new(),
        }
    }

    pub fn to_wire(&self) -> Value {
        let mut request = self.arguments.clone();
        request.insert("type".to_owned(), json!(self.kind.as_str()));
        Value::Object(request)
    }

    pub fn decode(value: &Value) -> Decoded<Self> {
        let Some(object) = value.as_object() else {
            return Err(Invalid("an effect request is an object".to_owned()));
        };
        let tag = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Invalid("an effect request has a string `type`".to_owned()))?;
        let kind = EffectKind::parse(tag)
            .ok_or_else(|| Invalid(format!("unknown orchestration effect type `{tag}`")))?;
        let mut arguments = object.clone();
        arguments.remove("type");
        Ok(Self { kind, arguments })
    }
}

/// `OrchestrationEffectStatusV2` (`EffectOutbox.ts` line 175).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EffectStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl EffectStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "running" => Some(Self::Running),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Whether the outbox is still waiting on this row.
    pub fn unsettled(self) -> bool {
        matches!(self, Self::Pending | Self::Running)
    }
}

/// An effect a decider asked for, before the commit writes it to the outbox.
///
/// `PendingOrchestrationEffectV2`. The original builds the id from the command
/// id and the effect type (`effect:${commandId}:thread-title.generate`), which
/// is what makes a replayed command enqueue the same row rather than a second
/// one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PendingEffect {
    pub id: EffectId,
    pub command_id: CommandId,
    pub thread_id: ThreadId,
    pub request: EffectRequest,
    pub available_at: Option<Timestamp>,
}

impl PendingEffect {
    /// The original's own id scheme, so a retry of one command converges on
    /// one outbox row.
    pub fn deterministic(
        command_id: CommandId,
        thread_id: ThreadId,
        request: EffectRequest,
    ) -> Self {
        let id = EffectId::new(format!("effect:{command_id}:{}", request.kind.as_str()));
        Self {
            id,
            command_id,
            thread_id,
            request,
            available_at: None,
        }
    }

    pub fn at(mut self, available_at: Timestamp) -> Self {
        self.available_at = Some(available_at);
        self
    }
}

/// `cancelUnsettled`: which of a thread's unsettled effects a plan cancels,
/// and why.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CancelUnsettled {
    pub effect_kinds: Vec<EffectKind>,
    pub reason: String,
}
