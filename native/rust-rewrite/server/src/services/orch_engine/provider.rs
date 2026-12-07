//! The seam with Dot's provider runtime. **Provisional**: open decision 6 of
//! `tasks/RUST-ORCH-PLAN.md` asks Dot to sign this off, and until that happens
//! it changes by agreement recorded in `RUST-ORCH-PLAN.md` and `TASKS.md`.
//!
//! Ported from `packages/provider-core/src/server/ProviderAdapter.ts`
//! (`ProviderAdapterV2` line 898 and `ProviderAdapterV2SessionRuntime` line
//! 774) and `orchestration-v2/ProviderAdapterRegistry.ts`, to the shape
//! `RUST-ORCH-PLAN.md` section 2.1 specifies.
//!
//! The engine names no ACP transport type. The text-only adapter in
//! `server/src/acp_provider_adapter.rs` is tested over injected streams and
//! is not registered by startup. Provider-bound commands still refuse with
//! the original lookup error when no adapter has been registered. The
//! generated engine path uses `fake.rs`.
//!
//! Section 2.1 is a subset of the original interface. These members of
//! `ProviderAdapterV2SessionRuntime` are not in it and are not here, each
//! absent member meaning the capability is not advertised:
//! `hasPendingBackgroundWork`, `hasPendingBackgroundWorkForThread`,
//! `nativeTurnKept`, `getModelContextWindow`, `canReuseContextUsage`,
//! `normalizeThreadLoadModelSelection`, `stopTask`, `awaitBackgroundTasks`,
//! `uploadFeedback`, `mcpApps`, `mcpSignIn`, and the adapter's own `retired`.
//! Each is optional in the original, so adding one later breaks no caller. The
//! list is in `tasks/RUST-SWARM-ORCH-CORE.md` as a gap for Dot's sign-off;
//! `nativeTurnKept` and `backgroundTasksEndWithProcess` are open decision 9.

use std::sync::Arc;
use std::sync::LazyLock;

use serde_json::{Map, Value};
use tokio::sync::broadcast;

use super::errors::{Decoded, Invalid};
use super::ids::{
    CheckpointId, MessageId, NodeId, ProviderInstanceId, ProviderSessionId, ProviderTurnId,
    RunAttemptId, RunId, RuntimeRequestId, ThreadId,
};
use super::store::BoxFut;

const ADAPTER_EVENT_CATALOG: &str = include_str!("adapter-events.tsv");

/// `ProviderAdapterV2Error`: why an adapter call failed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AdapterError {
    /// The original's own `_tag`, carried through so the engine can map a
    /// provider failure to the turn-terminal shape without interpreting it.
    pub tag: String,
    pub message: String,
}

impl AdapterError {
    pub fn new(tag: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{}: {}", self.tag, self.message)
    }
}

pub type Adapted<T> = Result<T, AdapterError>;

/// One of the 17 adapter event types.
///
/// `ProviderAdapterV2Event` has 18 union members: `turn.terminal` appears
/// twice, once for a success and once for a failure, over the same type
/// string. `adapter-events.tsv` is generated from the union, and the two
/// `turn.terminal` members collapse to this one kind, which is what section
/// 2.1's single `TurnTerminal` variant does too.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct AdapterEventKind(&'static str);

impl AdapterEventKind {
    // A locally constructed, display-only hint. Keep it outside the
    // original protocol catalog so parse() never admits it as a wire fact.
    pub(crate) const BOUND_ACP_PREVIEW_PREFIX: Self = Self("bound_acp.preview_prefix");

    pub fn parse(tag: &str) -> Option<Self> {
        kinds().iter().find(|kind| kind.0 == tag).copied()
    }

    pub fn as_str(self) -> &'static str {
        self.0
    }
}

pub fn kinds() -> &'static [AdapterEventKind] {
    static KINDS: LazyLock<Vec<AdapterEventKind>> = LazyLock::new(|| {
        let mut kinds: Vec<AdapterEventKind> = Vec::new();
        for line in ADAPTER_EVENT_CATALOG.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let tag = line.split('\t').next().unwrap_or(line);
            if !kinds.iter().any(|kind| kind.0 == tag) {
                kinds.push(AdapterEventKind(tag));
            }
        }
        kinds
    });
    &KINDS
}

/// One event from a provider session.
///
/// The body is the original's own object, as with a command and a domain
/// event: ORCH-TURN's ingestor reads the fields each kind carries and turns
/// them into domain events. Keeping it a record is also what lets Dot's
/// adapter build an event without naming an engine struct per kind.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AdapterEvent {
    pub kind: AdapterEventKind,
    pub body: Map<String, Value>,
}

impl AdapterEvent {
    pub fn new(kind: AdapterEventKind, body: Map<String, Value>) -> Self {
        Self { kind, body }
    }

    pub fn decode(value: &Value) -> Decoded<Self> {
        let Some(object) = value.as_object() else {
            return Err(Invalid("an adapter event is an object".to_owned()));
        };
        let tag = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Invalid("an adapter event has a string `type`".to_owned()))?;
        let kind = AdapterEventKind::parse(tag)
            .ok_or_else(|| Invalid(format!("unknown provider adapter event `{tag}`")))?;
        let mut body = object.clone();
        body.remove("type");
        Ok(Self { kind, body })
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        self.body.get(name).filter(|value| !value.is_null())
    }

    pub fn str_field(&self, name: &str) -> Option<&str> {
        self.field(name).and_then(Value::as_str)
    }
}

/// `ProviderAdapterV2RuntimePolicy`: the sandbox and approval settings a
/// session or a turn runs under.
pub type RuntimePolicySnapshot = Map<String, Value>;

/// `ModelSelection`.
pub type ModelSelection = Map<String, Value>;

pub struct OpenSessionInput {
    pub thread_id: ThreadId,
    pub provider_session_id: ProviderSessionId,
    pub model_selection: ModelSelection,
    pub runtime_policy: RuntimePolicySnapshot,
    /// The remaining `ProviderAdapterV2OpenSessionInput` fields, which only
    /// an adapter reads.
    pub rest: Map<String, Value>,
}

pub struct EnsureThreadInput {
    pub thread_id: ThreadId,
    pub model_selection: ModelSelection,
    pub runtime_policy: RuntimePolicySnapshot,
    pub rest: Map<String, Value>,
}

pub struct ResumeThreadInput {
    pub provider_thread: Value,
    pub thread_id: Option<ThreadId>,
    pub model_selection: Option<ModelSelection>,
    pub runtime_policy: Option<RuntimePolicySnapshot>,
    /// The native session is the thread's only copy of an imported history,
    /// so a resume fails rather than starting empty when it is gone.
    pub imported_native_session: bool,
}

pub struct TurnInput {
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub run_ordinal: i64,
    pub provider_turn_ordinal: i64,
    pub attempt_id: RunAttemptId,
    pub root_node_id: NodeId,
    pub app_thread: Value,
    pub provider_thread: Value,
    pub message: Value,
    pub model_selection: ModelSelection,
    pub runtime_policy: RuntimePolicySnapshot,
    pub rest: Map<String, Value>,
}

pub struct SteerInput {
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub provider_thread: Value,
    pub provider_turn_id: ProviderTurnId,
    pub message: Value,
    pub rest: Map<String, Value>,
}

pub struct InterruptInput {
    pub provider_thread: Value,
    pub provider_turn_id: ProviderTurnId,
    pub rest: Map<String, Value>,
}

pub struct ResumeTurnInput {
    pub provider_thread: Value,
    pub message_id: MessageId,
    pub rest: Map<String, Value>,
}

pub struct RuntimeRequestResponseInput {
    pub request_id: RuntimeRequestId,
    pub rest: Map<String, Value>,
}

pub struct ReadSnapshotInput {
    pub provider_thread: Value,
}

/// `ProviderAdapterV2RollbackTarget`.
pub enum RollbackTarget {
    ThreadStart {
        checkpoint_id: CheckpointId,
    },
    ProviderTurn {
        checkpoint_id: CheckpointId,
        app_run_ordinal: i64,
        provider_turn: Value,
    },
}

pub struct RollbackInput {
    pub provider_thread: Value,
    pub target: RollbackTarget,
    pub provider_thread_turns: Vec<Value>,
}

pub struct ForkInput {
    pub source_provider_thread: Value,
    pub target_thread_id: ThreadId,
    pub rest: Map<String, Value>,
}

pub struct ApplyModelSelectionInput {
    pub provider_thread: Value,
    pub model_selection: ModelSelection,
}

pub struct ApplyTitleInput {
    pub provider_thread: Value,
    pub title: String,
}

pub struct StopSubagentInput {
    pub provider_thread: Value,
    pub native_task_id: String,
    /// A delayed Stop must not interrupt a task resumed after the request.
    pub requested_at: Option<String>,
}

pub struct UnloadInput {
    pub provider_thread: Value,
    pub await_closed: bool,
    pub archive: bool,
}

pub struct HistoryInput {
    pub provider_thread: Value,
    pub messages: Vec<Value>,
    pub context: String,
}

/// `ProviderAdapterV2ThreadSnapshot`.
pub struct ThreadSnapshot {
    pub provider_thread: Value,
    pub messages: Vec<Value>,
    pub runtime_requests: Vec<Value>,
    pub rest: Map<String, Value>,
}

/// `ProviderAdapterV2SubagentOutcome`.
pub struct SubagentOutcome {
    pub status: String,
    pub completed_at: String,
}

/// `ProviderSelectionTransitionInput` / `...Plan`
/// (`provider-core/src/server/selectionTransition.ts`).
pub struct SelectionTransitionInput {
    pub provider_thread: Option<Value>,
    pub previous: ModelSelection,
    pub next: ModelSelection,
    pub rest: Map<String, Value>,
}

pub struct SelectionTransitionPlan {
    pub body: Map<String, Value>,
}

/// `OrchestrationV2ProviderCapabilities`.
pub type ProviderCapabilities = Map<String, Value>;

/// `OrchestrationV2ProviderSession`, the record the engine projects.
pub type ProviderSessionRecord = Value;

/// `OrchestrationV2ProviderThread`.
pub type ProviderThreadRecord = Value;

pub trait ProviderAdapter: Send + Sync {
    fn instance_id(&self) -> &ProviderInstanceId;

    /// `ProviderDriverKind` is a branded slug, not a closed enum.
    fn driver(&self) -> &str;

    /// Set when the runtime rates its own version at the handshake; the host
    /// then skips its compatibility check, which only knows the version from
    /// the last status probe.
    fn checks_version_at_handshake(&self) -> bool {
        false
    }

    fn capabilities(&self) -> BoxFut<'_, Adapted<ProviderCapabilities>>;

    fn plan_selection_transition<'a>(
        &'a self,
        input: SelectionTransitionInput,
    ) -> BoxFut<'a, Adapted<SelectionTransitionPlan>>;

    fn open_session<'a>(
        &'a self,
        input: OpenSessionInput,
    ) -> BoxFut<'a, Adapted<Arc<dyn ProviderSession>>>;
}

pub trait ProviderSession: Send + Sync {
    fn provider_session(&self) -> &ProviderSessionRecord;

    /// The peer's current model at handshake, when it was explicitly
    /// advertised and validated. An application selection is not proof.
    fn confirmed_startup_model(&self) -> Option<&str> {
        None
    }

    /// Every adapter event for this session. Multi-consumer, because the
    /// engine fans one session out to the ingestor and to the subscriptions.
    fn subscribe(&self) -> broadcast::Receiver<AdapterEvent>;

    /// False keeps a conversation alive when the provider cannot restore it
    /// after a restart.
    fn can_resume_after_restart(&self) -> bool {
        true
    }

    /// True only when every background task and open tool call of this
    /// session ends with its process, so releasing the session may clear the
    /// roster instead of leaving threads Waiting.
    fn background_tasks_end_with_process(&self) -> bool {
        false
    }

    fn ensure_thread<'a>(
        &'a self,
        input: EnsureThreadInput,
    ) -> BoxFut<'a, Adapted<ProviderThreadRecord>>;

    fn resume_thread<'a>(
        &'a self,
        input: ResumeThreadInput,
    ) -> BoxFut<'a, Adapted<ProviderThreadRecord>>;

    fn start_turn<'a>(&'a self, input: TurnInput) -> BoxFut<'a, Adapted<()>>;

    fn steer_turn<'a>(&'a self, input: SteerInput) -> BoxFut<'a, Adapted<()>>;

    fn interrupt_turn<'a>(&'a self, input: InterruptInput) -> BoxFut<'a, Adapted<()>>;

    fn respond_to_runtime_request<'a>(
        &'a self,
        input: RuntimeRequestResponseInput,
    ) -> BoxFut<'a, Adapted<()>>;

    fn read_thread_snapshot<'a>(
        &'a self,
        input: ReadSnapshotInput,
    ) -> BoxFut<'a, Adapted<ThreadSnapshot>>;

    fn rollback_thread<'a>(&'a self, input: RollbackInput) -> BoxFut<'a, Adapted<ThreadSnapshot>>;

    fn fork_thread<'a>(&'a self, input: ForkInput) -> BoxFut<'a, Adapted<ProviderThreadRecord>>;

    // Optional in the original. `None` means the capability is not advertised,
    // and the engine falls back to what the next turn does.

    fn apply_model_selection<'a>(
        &'a self,
        _input: ApplyModelSelectionInput,
    ) -> Option<BoxFut<'a, Adapted<()>>> {
        None
    }

    fn apply_thread_title<'a>(
        &'a self,
        _input: ApplyTitleInput,
    ) -> Option<BoxFut<'a, Adapted<()>>> {
        None
    }

    fn resume_turn<'a>(&'a self, _input: ResumeTurnInput) -> Option<BoxFut<'a, Adapted<()>>> {
        None
    }

    fn compact_thread<'a>(&'a self, _input: TurnInput) -> Option<BoxFut<'a, Adapted<()>>> {
        None
    }

    fn stop_subagent<'a>(
        &'a self,
        _input: StopSubagentInput,
    ) -> Option<BoxFut<'a, Adapted<Option<SubagentOutcome>>>> {
        None
    }

    fn unload_thread<'a>(&'a self, _input: UnloadInput) -> Option<BoxFut<'a, Adapted<()>>> {
        None
    }

    fn inject_history<'a>(&'a self, _input: HistoryInput) -> Option<BoxFut<'a, Adapted<bool>>> {
        None
    }
}
