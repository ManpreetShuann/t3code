//! Read-only eligibility for a narrow ordinary manual queue start.
//!
//! Orchestrator's queued-run.start command first validates a stopped thread
//! and unholds its queue in a receipt-backed write. Only then does the
//! independent queue drain resolve providers, reserve execution state and
//! enqueue provider-turn.start. This helper does neither of those writes.

use std::collections::HashSet;

use serde_json::Value;

use crate::services::orch_engine::{
    command::ServerCommand,
    ids::{MessageId, ProjectId, ProviderInstanceId, RunId, ThreadId},
    state::{ThreadState, field, record_id},
};

/// Provider policy evidence resolved from the same scoped projection/settings.
/// The usage limit is the selected provider's result from the pinned
/// usageLimitBlockedRun, not a note extracted from the prompt.
pub struct ManualQueueStartPolicy<'a> {
    pub project: &'a ProjectId,
    pub provider: &'a ProviderInstanceId,
    pub provider_enabled: bool,
    pub usage_limit: ManualUsageLimitEvidence<'a>,
}

pub enum ManualUsageLimitEvidence<'a> {
    Clear,
    BlockedRun(&'a RunId),
}

#[derive(Debug, PartialEq, Eq)]
pub struct ManualQueueStartCandidate {
    pub thread: ThreadId,
    pub run: RunId,
    pub message: MessageId,
    pub provider: ProviderInstanceId,
    /// A held prompt is eligible for explicit Send now; acceptance clears
    /// holds in a separate receipt-backed write in the original.
    pub was_held: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ManualQueueStartError {
    InvalidCommand,
    InvalidSnapshot,
    InactiveThread,
    ActiveSibling,
    MissingQueuedRun,
    UnsupportedPrompt,
    UnresolvedProviderPolicy,
    ProviderDisabled,
    UsageLimit,
    WorktreeSetupPending,
}

struct CheckedRun<'a> {
    record: &'a Value,
    id: &'a str,
    status: &'a str,
    provider: &'a str,
    ordinal: u64,
    started: Option<i64>,
    ended: Option<i64>,
    held: bool,
}

/// Runs ordinary-text preflight on a complete, trusted local projection;
/// it is not a durable queue claim. Missing/ambiguous policy or records are
/// refusals, never proof that Send now may start an adapter. Moving/guest/
/// delegated threads and special queued deliveries are outside this slice.
/// No provider lookup, worktree or checkpoint action.
pub fn check_manual_queued_start(
    snapshot: &ThreadState,
    command: &ServerCommand,
    policy: &ManualQueueStartPolicy<'_>,
) -> Result<ManualQueueStartCandidate, ManualQueueStartError> {
    use ManualQueueStartError as Error;

    if command.type_tag() != "queued-run.start"
        || !entity(command.command_id().as_str())
        || !entity(command.thread_id().as_str())
    {
        return Err(Error::InvalidCommand);
    }
    let selected_id = command
        .str_field("runId")
        .ok()
        .filter(|id| entity(id))
        .ok_or(Error::InvalidCommand)?;
    let thread_id = command.thread_id().as_str();
    let thread = snapshot.thread.as_ref().ok_or(Error::InvalidSnapshot)?;
    if record_id(thread) != Some(thread_id) {
        return Err(Error::InvalidSnapshot);
    }
    if !["archivedAt", "deletedAt"]
        .into_iter()
        .all(|key| thread.get(key).is_some())
    {
        return Err(Error::InvalidSnapshot);
    }
    if !null(thread, "archivedAt") || !null(thread, "deletedAt") {
        return Err(Error::InactiveThread);
    }
    if [
        "guestShare",
        "delegatedFrom",
        "handoff",
        "linkOrigin",
        "workflowRun",
        "forkedFrom",
    ]
    .into_iter()
    .any(|key| nonnull(thread, key))
        || thread.get("lineage").is_some_and(|lineage| {
            !null(lineage, "parentThreadId")
                || !null(lineage, "relationshipToParent")
                || field(lineage, "rootThreadId") != Some(thread_id)
                || lineage.get("sideChat").is_some()
        })
        || !snapshot.subagents.is_empty()
        || !snapshot.runtime_requests.is_empty()
        || !snapshot.context_handoffs.is_empty()
        || !snapshot.context_transfers.is_empty()
    {
        return Err(Error::UnsupportedPrompt);
    }
    let project = field(thread, "projectId")
        .filter(|id| entity(id))
        .ok_or(Error::InvalidSnapshot)?;
    let worktree = match thread.get("worktreePath") {
        Some(Value::Null) => None,
        Some(Value::String(path)) if entity(path) => Some(path.as_str()),
        _ => return Err(Error::InvalidSnapshot),
    };

    let mut seen_ids = HashSet::new();
    let mut ordinals = HashSet::new();
    let mut runs = Vec::with_capacity(snapshot.runs.len());
    for record in &snapshot.runs {
        let row = check_run(record, thread_id).ok_or(Error::InvalidSnapshot)?;
        if !seen_ids.insert(row.id) || !ordinals.insert(row.ordinal) {
            return Err(Error::InvalidSnapshot);
        }
        runs.push(row);
    }
    if runs
        .iter()
        .any(|row| matches!(row.status, "preparing" | "starting" | "running" | "waiting"))
    {
        return Err(Error::ActiveSibling);
    }
    let selected = runs
        .iter()
        .find(|row| row.id == selected_id && row.status == "queued")
        .ok_or(Error::MissingQueuedRun)?;

    // The accepted command affects every queued hold, not only the selected
    // row. Restrict this fixture gate to threads whose queued deliveries are
    // all known ordinary user prompts.
    let mut queued_messages = HashSet::new();
    for queued in runs.iter().filter(|row| row.status == "queued") {
        let message_id = field(queued.record, "userMessageId")
            .filter(|id| entity(id))
            .ok_or(Error::InvalidSnapshot)?;
        if !queued_messages.insert(message_id) {
            return Err(Error::InvalidSnapshot);
        }
        let mut matches = snapshot
            .messages
            .iter()
            .filter(|row| record_id(row) == Some(message_id));
        let message = matches.next().ok_or(Error::InvalidSnapshot)?;
        if matches.next().is_some() {
            return Err(Error::InvalidSnapshot);
        }
        if !is_ordinary_prompt(queued, thread_id, message) {
            return Err(Error::UnsupportedPrompt);
        }
    }
    let selected_message_id =
        field(selected.record, "userMessageId").ok_or(Error::InvalidSnapshot)?;

    if policy.project.as_str() != project || policy.provider.as_str() != selected.provider {
        return Err(Error::UnresolvedProviderPolicy);
    }
    if let ManualUsageLimitEvidence::BlockedRun(blocked) = &policy.usage_limit {
        let provider_latest =
            latest_executed(runs.iter().filter(|row| row.provider == selected.provider));
        if !provider_latest.is_some_and(|row| row.status == "failed" && row.id == blocked.as_str())
        {
            return Err(Error::UnresolvedProviderPolicy);
        }
        // Unlike the automatic drain, explicit Send now cares only if the
        // globally latest executed run on this thread was the limited one.
        if latest_executed(runs.iter()).is_some_and(|row| row.id == blocked.as_str()) {
            return Err(Error::UsageLimit);
        }
    }
    if !policy.provider_enabled {
        return Err(Error::ProviderDisabled);
    }
    // This Orchestrator preflight scans all older failures/interruption, not
    // only the last executed run, unlike the UI worktree banner helper.
    if worktree.is_none()
        && runs.iter().any(|row| {
            matches!(row.status, "failed" | "interrupted")
                && row.started.is_none()
                && row
                    .record
                    .get("workspacePreparation")
                    .and_then(|value| field(value, "type"))
                    == Some("worktree")
        })
    {
        return Err(Error::WorktreeSetupPending);
    }

    Ok(ManualQueueStartCandidate {
        thread: command.thread_id().clone(),
        run: RunId::new(selected.id),
        message: MessageId::new(selected_message_id),
        provider: ProviderInstanceId::new(selected.provider),
        was_held: selected.held,
    })
}

fn check_run<'a>(record: &'a Value, thread_id: &str) -> Option<CheckedRun<'a>> {
    let id = record_id(record).filter(|id| entity(id))?;
    let status = field(record, "status")?;
    let provider = field(record, "providerInstanceId").filter(|id| slug(id))?;
    let ordinal = record
        .get("ordinal")?
        .as_u64()
        .filter(|ordinal| (1..=9_007_199_254_740_991).contains(ordinal))?;
    let started = optional_date(record, "startedAt")?;
    let ended = optional_date(record, "completedAt")?;
    if field(record, "threadId") != Some(thread_id)
        || !matches!(
            status,
            "preparing"
                | "queued"
                | "starting"
                | "running"
                | "waiting"
                | "completed"
                | "interrupted"
                | "failed"
                | "cancelled"
                | "rolled_back"
        )
    {
        return None;
    }
    let held = match record.get("queueHeld") {
        None => false,
        Some(value) => value.as_bool()?,
    };
    Some(CheckedRun {
        record,
        id,
        status,
        provider,
        ordinal,
        started,
        ended,
        held,
    })
}

fn is_ordinary_prompt(run: &CheckedRun<'_>, thread_id: &str, message: &Value) -> bool {
    let model_matches = run.record.get("modelSelection").is_some_and(|model| {
        field(model, "instanceId") == Some(run.provider)
            && field(model, "model").is_some_and(entity)
    });
    model_matches
        && run.started.is_none()
        && run.ended.is_none()
        && ![
            "delegatedCompletion",
            "delegatedTaskId",
            "contextHandoffId",
            "restartContinuationOfRunId",
            "manualContinuationOfRunId",
            "usageLimitContinuationOfRunId",
            "workspacePreparation",
            "freshContext",
            "steerWhenReadyRunId",
            "sourcePlanRef",
            "outputSchema",
        ]
        .into_iter()
        .any(|key| nonnull(run.record, key))
        && field(message, "threadId") == Some(thread_id)
        && field(message, "runId") == Some(run.id)
        && field(message, "role") == Some("user")
        && field(message, "createdBy") == Some("user")
        && matches!(field(message, "creationSource"), Some("web" | "mobile"))
        && message.get("streaming").and_then(Value::as_bool) == Some(false)
        && message
            .get("attachments")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
        && field(message, "text").is_some_and(|text| {
            text.len() <= 64 * 1024
                && !text.contains('\0')
                && !text.trim().is_empty()
                && !text.trim_start().starts_with('/')
        })
        && ![
            "context",
            "delegatedCompletion",
            "notification",
            "followsThreadSelection",
            "linkedSender",
            "scheduledTaskId",
            "senderThreadId",
            "workflowScript",
            "idleCompaction",
            "guestMessageId",
        ]
        .into_iter()
        .any(|key| message.get(key).is_some())
}

/// Pinned latestExecutedRun excludes queued and never-started cancelled work,
/// then orders by completion timestamp (unfinished last), then ordinal.
fn latest_executed<'a, 'r>(
    runs: impl Iterator<Item = &'r CheckedRun<'a>>,
) -> Option<&'r CheckedRun<'a>>
where
    'a: 'r,
{
    runs.filter(|row| {
        row.status != "queued" && !(row.status == "cancelled" && row.started.is_none())
    })
    .max_by_key(|row| (row.ended.unwrap_or(i64::MAX), row.ordinal))
}

fn optional_date(record: &Value, key: &str) -> Option<Option<i64>> {
    match record.get(key)? {
        Value::Null => Some(None),
        Value::String(value) if value.ends_with('Z') => value
            .parse::<jiff::Timestamp>()
            .ok()
            .map(|stamp| Some(stamp.as_millisecond())),
        _ => None,
    }
}

fn null(record: &Value, key: &str) -> bool {
    record.get(key).is_some_and(Value::is_null)
}

fn nonnull(record: &Value, key: &str) -> bool {
    record.get(key).is_some_and(|value| !value.is_null())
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
