//! Why a command was refused, and the wire shape each refusal takes.
//!
//! Ported from `OrchestratorV2Error` (`orchestration-v2/Orchestrator.ts` line
//! 414): a union of 13 `Schema.TaggedError` classes. Two things about that
//! union decide this file's shape.
//!
//! First, each class's `message` is an overridden getter, not a schema field,
//! so it is not on the wire. A reply that carried one would fail the original
//! schemas under `onExcessProperty: "error"`. [`Rejection::to_wire`] therefore
//! emits `_tag` and the declared fields only, and [`Rejection::message`]
//! reproduces the getter for a log line.
//!
//! Second, every class declares `cause: Schema.optional(Schema.Defect())`.
//! A defect is an arbitrary unserialized value, so, as `services/orchestration`
//! already does for its own errors, `cause` is left out.
//!
//! `tasks/RUST-ORCH-PLAN.md` section 1.3 also sketched `ProviderInstanceDisabled`
//! and `WorktreeRestore` variants. Neither is in `OrchestratorV2Error`:
//! the first is `ThreadManagementProviderInstanceDisabledError` (`ws.ts` line
//! 2263) and the second belongs to `workspace/restoreMissingWorktree.ts`. Each
//! is its own slice's to add, and the correction is recorded in
//! `tasks/RUST-SWARM-ORCH-CORE.md`.

use serde_json::{Value, json};

use super::ids::{CommandId, ProviderInstanceId, ThreadId};

/// Which of the two per-thread mode settings a refusal was about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModeKind {
    Runtime,
    Interaction,
}

impl ModeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "runtime",
            Self::Interaction => "interaction",
        }
    }
}

/// Whether a thread has started moving to a linked environment or has gone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MovedState {
    Departing,
    Departed,
}

impl MovedState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Departing => "departing",
            Self::Departed => "departed",
        }
    }
}

/// What the runtime-mode ceiling refused: the mode change itself, or a turn
/// the thread's current mode is no longer allowed to take.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CeilingRefusal {
    Mode,
    Turn,
}

impl CeilingRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::Turn => "turn",
        }
    }
}

/// `RuntimeMode` (`packages/contracts/src/providerPolicy.ts` line 25), least
/// privileged first. The order is the original's `RUNTIME_MODE_RANK`, so
/// `Ord` answers `isRuntimeModeAbove`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl RuntimeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
        }
    }

    /// `RUNTIME_MODE_LABELS` (`packages/contracts/src/managedPolicy.ts` line
    /// 176), which only a message uses.
    pub fn label(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "Supervised",
            Self::AutoAcceptEdits => "Auto-accept edits",
            Self::Auto => "Auto",
            Self::FullAccess => "Full access",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "approval-required" => Some(Self::ApprovalRequired),
            "auto-accept-edits" => Some(Self::AutoAcceptEdits),
            "auto" => Some(Self::Auto),
            "full-access" => Some(Self::FullAccess),
            _ => None,
        }
    }

    /// `isRuntimeModeAbove`: no ceiling allows every mode.
    pub fn is_above(self, ceiling: Option<Self>) -> bool {
        ceiling.is_some_and(|ceiling| self > ceiling)
    }
}

/// `DEFAULT_RUNTIME_MODE`.
pub const DEFAULT_RUNTIME_MODE: RuntimeMode = RuntimeMode::FullAccess;

/// `ProviderInteractionMode`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InteractionMode {
    Default,
    Plan,
}

impl InteractionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "default" => Some(Self::Default),
            "plan" => Some(Self::Plan),
            _ => None,
        }
    }
}

/// A command refused before anything was committed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Rejection {
    /// `OrchestratorDispatchError`: the dispatch itself failed.
    Dispatch {
        command_id: CommandId,
        command_type: String,
    },
    /// `OrchestratorThreadAlreadyExistsError`.
    ThreadAlreadyExists {
        command_id: CommandId,
        thread_id: ThreadId,
    },
    /// `OrchestratorCommandRejectedError`: a decider said no.
    CommandRejected {
        command_id: CommandId,
        command_type: String,
    },
    /// `OrchestratorProjectionError`: the aggregate would not load.
    Projection { thread_id: ThreadId },
    /// `OrchestratorDomainEventStreamError`.
    DomainEventStream,
    /// `OrchestratorProviderAdapterError`.
    ProviderAdapter {
        command_id: CommandId,
        provider_instance_id: ProviderInstanceId,
    },
    /// `OrchestratorCommandPreviouslyRejectedError`: the receipt says this
    /// command id was refused before, so it is refused the same way again.
    CommandPreviouslyRejected {
        command_id: CommandId,
        command_type: String,
        detail: String,
    },
    /// `OrchestratorCommandIdConflictError`: the same command id, a different
    /// thread.
    CommandIdConflict {
        command_id: CommandId,
        command_type: String,
        receipt_thread_id: ThreadId,
        command_thread_id: ThreadId,
    },
    /// `OrchestratorSubagentThreadReadOnlyError`.
    SubagentThreadReadOnly {
        command_id: CommandId,
        thread_id: ThreadId,
    },
    /// `OrchestratorThreadMovedError`.
    ThreadMoved {
        command_id: CommandId,
        thread_id: ThreadId,
        label: String,
        state: MovedState,
    },
    /// `OrchestratorThreadAboveModeLimitError`.
    ThreadAboveModeLimit {
        command_id: CommandId,
        thread_id: ThreadId,
        mode: ModeKind,
        runtime_mode: RuntimeMode,
        interaction_mode: InteractionMode,
    },
    /// `OrchestratorProviderSelectionBusyError`.
    ProviderSelectionBusy {
        command_id: CommandId,
        thread_id: ThreadId,
    },
    /// `OrchestratorRuntimeModeAboveCeilingError`.
    RuntimeModeAboveCeiling {
        command_id: CommandId,
        thread_id: ThreadId,
        refused: CeilingRefusal,
        runtime_mode: RuntimeMode,
        max_runtime_mode: RuntimeMode,
        organization: String,
    },
    /// This port only: a command the engine decodes but does not yet carry
    /// out. It reaches the client as `OrchestratorCommandRejectedError` with
    /// the detail in the log, because the original has no tag for it.
    Unsupported {
        command_id: CommandId,
        command_type: String,
        detail: String,
    },
    /// A rejection whose `cause` chain ends in a message of its own, which
    /// `userFacingDispatchErrorMessage` reports. Only the wire `detail`
    /// changes; the tag, fields and receipt message are the inner one's.
    Caused {
        rejection: Box<Rejection>,
        cause: String,
    },
}

impl Rejection {
    /// A command, or a case of one, that needs a seam this server has not
    /// ported yet.
    pub fn unported(command_id: &CommandId, command_type: &str) -> Self {
        Self::Unsupported {
            command_id: command_id.clone(),
            command_type: command_type.to_owned(),
            detail: format!("The {command_type} command is not available on this server yet."),
        }
    }

    /// This rejection with the message its `cause` chain ends in.
    pub fn caused(self, cause: impl Into<String>) -> Self {
        Self::Caused {
            rejection: Box::new(self),
            cause: cause.into(),
        }
    }

    /// The tag the client sees. `Unsupported` borrows the rejected-command tag
    /// so a client that only decodes `OrchestratorV2Error` still reads it.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Caused { rejection, .. } => rejection.tag(),
            Self::Dispatch { .. } => "OrchestratorDispatchError",
            Self::ThreadAlreadyExists { .. } => "OrchestratorThreadAlreadyExistsError",
            Self::CommandRejected { .. } | Self::Unsupported { .. } => {
                "OrchestratorCommandRejectedError"
            }
            Self::Projection { .. } => "OrchestratorProjectionError",
            Self::DomainEventStream => "OrchestratorDomainEventStreamError",
            Self::ProviderAdapter { .. } => "OrchestratorProviderAdapterError",
            Self::CommandPreviouslyRejected { .. } => "OrchestratorCommandPreviouslyRejectedError",
            Self::CommandIdConflict { .. } => "OrchestratorCommandIdConflictError",
            Self::SubagentThreadReadOnly { .. } => "OrchestratorSubagentThreadReadOnlyError",
            Self::ThreadMoved { .. } => "OrchestratorThreadMovedError",
            Self::ThreadAboveModeLimit { .. } => "OrchestratorThreadAboveModeLimitError",
            Self::ProviderSelectionBusy { .. } => "OrchestratorProviderSelectionBusyError",
            Self::RuntimeModeAboveCeiling { .. } => "OrchestratorRuntimeModeAboveCeilingError",
        }
    }

    /// The error object, with the declared fields and nothing else.
    pub fn to_wire(&self) -> Value {
        let tag = self.tag();
        match self {
            Self::Caused { rejection, .. } => rejection.to_wire(),
            Self::Dispatch {
                command_id,
                command_type,
            }
            | Self::CommandRejected {
                command_id,
                command_type,
            }
            | Self::Unsupported {
                command_id,
                command_type,
                ..
            } => json!({"_tag": tag, "commandId": command_id, "commandType": command_type}),
            Self::ThreadAlreadyExists {
                command_id,
                thread_id,
            }
            | Self::SubagentThreadReadOnly {
                command_id,
                thread_id,
            }
            | Self::ProviderSelectionBusy {
                command_id,
                thread_id,
            } => json!({"_tag": tag, "commandId": command_id, "threadId": thread_id}),
            Self::Projection { thread_id } => json!({"_tag": tag, "threadId": thread_id}),
            Self::DomainEventStream => json!({"_tag": tag}),
            Self::ProviderAdapter {
                command_id,
                provider_instance_id,
            } => json!({
                "_tag": tag,
                "commandId": command_id,
                "providerInstanceId": provider_instance_id,
            }),
            Self::CommandPreviouslyRejected {
                command_id,
                command_type,
                detail,
            } => json!({
                "_tag": tag,
                "commandId": command_id,
                "commandType": command_type,
                "detail": detail,
            }),
            Self::CommandIdConflict {
                command_id,
                command_type,
                receipt_thread_id,
                command_thread_id,
            } => json!({
                "_tag": tag,
                "commandId": command_id,
                "commandType": command_type,
                "receiptThreadId": receipt_thread_id,
                "commandThreadId": command_thread_id,
            }),
            Self::ThreadMoved {
                command_id,
                thread_id,
                label,
                state,
            } => json!({
                "_tag": tag,
                "commandId": command_id,
                "threadId": thread_id,
                "label": label,
                "state": state.as_str(),
            }),
            Self::ThreadAboveModeLimit {
                command_id,
                thread_id,
                mode,
                runtime_mode,
                interaction_mode,
            } => json!({
                "_tag": tag,
                "commandId": command_id,
                "threadId": thread_id,
                "mode": mode.as_str(),
                "runtimeMode": runtime_mode.as_str(),
                "interactionMode": interaction_mode.as_str(),
            }),
            Self::RuntimeModeAboveCeiling {
                command_id,
                thread_id,
                refused,
                runtime_mode,
                max_runtime_mode,
                organization,
            } => json!({
                "_tag": tag,
                "commandId": command_id,
                "threadId": thread_id,
                "refused": refused.as_str(),
                "runtimeMode": runtime_mode.as_str(),
                "maxRuntimeMode": max_runtime_mode.as_str(),
                "organization": organization,
            }),
        }
    }

    /// What each class's `message` getter returns. Not on the wire; this is
    /// for a server log and a test's failure output.
    pub fn message(&self) -> String {
        match self {
            Self::Caused { rejection, .. } => rejection.message(),
            Self::Dispatch {
                command_id,
                command_type,
            } => format!("Failed to dispatch orchestration command {command_type} ({command_id})."),
            Self::ThreadAlreadyExists { thread_id, .. } => {
                format!("Thread {thread_id} already exists. Use a new thread id.")
            }
            Self::CommandRejected {
                command_id,
                command_type,
            } => format!(
                "Orchestration command {command_type} ({command_id}) was rejected before commit."
            ),
            Self::Projection { thread_id } => {
                format!("Failed to load orchestration projection for thread {thread_id}.")
            }
            Self::DomainEventStream => {
                "Failed while streaming orchestration domain events.".to_owned()
            }
            Self::ProviderAdapter { command_id, .. } => format!(
                "Provider adapter failed while dispatching orchestration command {command_id}."
            ),
            Self::CommandPreviouslyRejected {
                command_id, detail, ..
            } => format!("Command {command_id} was previously rejected: {detail}"),
            Self::CommandIdConflict {
                command_id,
                receipt_thread_id,
                command_thread_id,
                ..
            } => format!(
                "Command {command_id} was already handled for thread {receipt_thread_id} and \
                 cannot be replayed for {command_thread_id}."
            ),
            Self::SubagentThreadReadOnly { .. } => {
                "This subagent is run by its provider and cannot take messages. Message the \
                 parent thread instead."
                    .to_owned()
            }
            Self::ThreadMoved { label, state, .. } => match state {
                MovedState::Departed => format!("This thread moved to {label}. Continue it there."),
                MovedState::Departing => format!("This thread is moving to {label}."),
            },
            Self::ThreadAboveModeLimit {
                thread_id,
                runtime_mode,
                interaction_mode,
                ..
            } => format!(
                "Thread {thread_id} now runs in {}/{} mode, above what this caller may change.",
                runtime_mode.as_str(),
                interaction_mode.as_str()
            ),
            Self::ProviderSelectionBusy { thread_id, .. } => format!(
                "Thread {thread_id} has an active turn. Wait for it to finish, then retry the \
                 provider selection change."
            ),
            Self::RuntimeModeAboveCeiling {
                refused,
                max_runtime_mode,
                organization,
                ..
            } => {
                // `managedRuntimeModeCeilingMessage`, then the mode-change hint.
                let limit = format!(
                    "{organization} limits threads to {}.",
                    max_runtime_mode.label()
                );
                match refused {
                    CeilingRefusal::Turn => {
                        format!("{limit} Switch this thread's mode to continue.")
                    }
                    CeilingRefusal::Mode => limit,
                }
            }
            Self::Unsupported { detail, .. } => detail.clone(),
        }
    }

    /// The detail `userFacingDispatchErrorMessage` (`UserFacingErrors.ts` line
    /// 140) picks out of this rejection.
    ///
    /// That function walks the error and its `cause`/`error`/`errors` chain,
    /// takes each value's `detail`-or-`message` (a `TaggedError` is an `Error`,
    /// so the `instanceof Error` arm wins and it is always the `message`
    /// getter, even on the two classes that declare a `detail` field), drops
    /// every message starting with one of its three generic dispatch prefixes,
    /// and returns the last one left. A rejection built here carries no cause,
    /// so the chain is one value long: its own message, unless that message is
    /// one of the generic ones.
    pub fn user_facing_detail(&self) -> Option<String> {
        if let Self::Caused { rejection, cause } = self {
            return if GENERIC_PREFIXES
                .iter()
                .any(|prefix| cause.starts_with(prefix))
            {
                rejection.user_facing_detail()
            } else {
                Some(cause.clone())
            };
        }
        // The two getters that start with a `GENERIC_ERROR_PREFIXES` entry.
        if matches!(self, Self::Dispatch { .. } | Self::ProviderAdapter { .. }) {
            return None;
        }
        Some(self.message())
    }

    /// The error `orchestration.dispatchCommand` actually answers with.
    ///
    /// `ws.ts` line 2030 does not put an `OrchestratorV2Error` on the wire: it
    /// wraps every failure but `EnvironmentAuthorizationError` in
    /// `OrchestrationV2DispatchCommandError` (`contracts/orchestrationV2.ts`
    /// line 4669), whose `message` *is* a declared field, and whose `detail` is
    /// present only when `userFacingDispatchErrorMessage` found one. The
    /// `commandId` and `commandType` come from the decoded command, not from
    /// the rejection, so a rejection that names neither still reports them.
    /// `cause` is a `Defect` and so is left out, as everywhere else here.
    pub fn to_dispatch_error(&self, command_id: &CommandId, command_type: &str) -> Value {
        let detail = self.user_facing_detail();
        let mut error = json!({
            "_tag": "OrchestrationV2DispatchCommandError",
            "commandId": command_id,
            "commandType": command_type,
            "message": detail
                .clone()
                .unwrap_or_else(|| DISPATCH_FALLBACK_MESSAGE.to_owned()),
        });
        if let Some(detail) = detail {
            error["detail"] = Value::String(detail);
        }
        error
    }
}

/// `GENERIC_ERROR_PREFIXES` (`UserFacingErrors.ts` line 5).
const GENERIC_PREFIXES: &[&str] = &[
    DISPATCH_FALLBACK_MESSAGE,
    "Failed to dispatch orchestration command ",
    "Provider adapter failed while dispatching orchestration command ",
];

/// `ws.ts`'s message when `userFacingDispatchErrorMessage` finds no detail.
/// Also the first of `UserFacingErrors.ts`'s generic prefixes, so a message
/// built from it is never picked as a detail by a later wrapper.
pub const DISPATCH_FALLBACK_MESSAGE: &str = "Failed to dispatch orchestration V2 command";

/// Why a payload was not a command. The RPC lane turns a tagged error whose
/// tag ends in `InvalidPayload` into the original's pre-handler defect, so a
/// bad payload reads the same as it does in the original.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Invalid(pub String);

pub type Decoded<T> = Result<T, Invalid>;

impl Invalid {
    pub fn to_wire(&self) -> Value {
        json!({
            "_tag": "OrchestrationV2CommandInvalidPayload",
            "message": self.0,
        })
    }
}

/// Why a store call failed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl From<super::super::orchestration::db::StoreError> for StoreError {
    fn from(error: super::super::orchestration::db::StoreError) -> Self {
        Self(error.0)
    }
}
