//! The engine's identifier newtypes.
//!
//! Every id in the original is a branded string (`packages/contracts/src/
//! orchestrationV2.ts`: `ThreadId`, `RunId`, `CommandId` and the rest). The
//! store family (`services/orchestration`) keeps them as plain `String`,
//! because it only passes them to SQL. The engine routes on them: a run id
//! where a node id belongs would put events on the wrong record and the
//! compiler would not notice, so each one gets its own type here.
//!
//! Open decision 3 of `tasks/RUST-ORCH-PLAN.md` asked where these live. The
//! store family defines none, so they are defined here (recorded in
//! `tasks/RUST-SWARM-ORCH-CORE.md` as a default pending Manu/Dot).

use std::fmt;

use serde::{Deserialize, Serialize};

/// Declares one branded id. `Deserialize` accepts any string, so a payload
/// field is typed the moment it is decoded and never re-parsed.
macro_rules! id {
    ($($(#[$doc:meta])* $name:ident),* $(,)?) => {
        $(
            $(#[$doc])*
            #[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
            #[serde(transparent)]
            pub struct $name(String);

            impl $name {
                pub fn new(value: impl Into<String>) -> Self {
                    Self(value.into())
                }

                pub fn as_str(&self) -> &str {
                    &self.0
                }

                pub fn into_string(self) -> String {
                    self.0
                }
            }

            impl fmt::Display for $name {
                fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                    out.write_str(&self.0)
                }
            }

            impl From<&str> for $name {
                fn from(value: &str) -> Self {
                    Self(value.to_owned())
                }
            }

            impl From<String> for $name {
                fn from(value: String) -> Self {
                    Self(value)
                }
            }
        )*
    };
}

id! {
    /// The aggregate every command and event belongs to.
    ThreadId,
    /// One dispatch's idempotency key: the same id twice replays the first.
    CommandId,
    /// One domain event.
    EventId,
    RunId,
    /// One attempt of a run, after a restart or a provider failure.
    RunAttemptId,
    NodeId,
    SubagentId,
    MessageId,
    TurnItemId,
    PlanId,
    ProjectId,
    ProviderInstanceId,
    ProviderSessionId,
    ProviderThreadId,
    ProviderTurnId,
    RuntimeRequestId,
    CheckpointId,
    CheckpointScopeId,
    ContextHandoffId,
    ContextTransferId,
    GuestShareId,
    GuestMessageId,
    WorkflowRunId,
    /// A provider's own id for an event it raised, which marks the event as
    /// the provider's rather than the server's (`actor_kind` in the log).
    RawEventId,
    /// One queued or running row of the effect outbox.
    EffectId,
}

/// An ISO-8601 instant, as the wire and the event log both carry it
/// (`DateTimeUtc` in the contracts, a text column in sqlite).
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(String);

impl Timestamp {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The original writes `new Date().toISOString()`, which is always UTC
    /// with milliseconds and a `Z`.
    pub fn now() -> Self {
        Self(
            jiff::Timestamp::now()
                .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string(),
        )
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

/// Where a decider gets the ids and the uuids it needs.
///
/// A decider is pure, so it never calls `Uuid::new_v4` itself: the caller
/// seeds this, and a test seeds it with a fixed list to pin an event sequence
/// exactly. Mirrors the original's `DeterministicRuntime` testkit.
pub struct IdAllocator {
    seeded: std::collections::VecDeque<String>,
    issued: usize,
}

impl IdAllocator {
    /// Fresh uuids, for the server.
    pub fn random() -> Self {
        Self {
            seeded: std::collections::VecDeque::new(),
            issued: 0,
        }
    }

    /// A fixed sequence, for a test. Running past the end falls back to
    /// `uuid_v4`, so a test that needs more ids than it seeded still runs and
    /// fails on the id it did not pin, rather than panicking somewhere else.
    pub fn seeded(values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            seeded: values.into_iter().map(Into::into).collect(),
            issued: 0,
        }
    }

    pub fn next_id(&mut self) -> String {
        self.issued += 1;
        self.seeded
            .pop_front()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
    }

    /// How many ids the decider took, which a test asserts to catch an extra
    /// record nobody meant to create.
    pub fn issued(&self) -> usize {
        self.issued
    }

    pub fn next_event_id(&mut self) -> EventId {
        EventId(self.next_id())
    }

    pub fn next_run_id(&mut self) -> RunId {
        RunId(self.next_id())
    }

    pub fn next_node_id(&mut self) -> NodeId {
        NodeId(self.next_id())
    }

    pub fn next_effect_id(&mut self) -> EffectId {
        EffectId(self.next_id())
    }
}
