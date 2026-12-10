//! `thread.fork` and `thread.merge_back`, which key on `targetThreadId` and
//! read their `sourceThreadId`'s aggregate from `RuntimePolicy::fork_source`.
//!
//! Ported from `Orchestrator.ts`: `dispatchThreadFork` (with
//! `ThreadForkService.plan` and `threadGroups.ts::newGroupFor`) and
//! `dispatchThreadMergeBack`, with their helpers `runForSourcePoint`,
//! `providerThreadForRun`, `providerTurnForRun` and
//! `contextSourcePointForRun`. A fork copies no messages or turns: it writes
//! the new thread's record and a pending `fork` context transfer that the
//! target's first run consumes.

use serde_json::{Map, Value, json};

use super::command::ServerCommand;
use super::decide_run::run_state::{is_active_run, latest_executed_run, status};
use super::decide_run::stop::encode_id_component;
use super::decider::DecideInput;
use super::errors::{InteractionMode, ModeKind, Rejection, RuntimeMode};
use super::event::{DomainEvent, EventKind};
use super::ids::{ProviderInstanceId, ThreadId, Timestamp};
use super::plan::{Decided, Plan};
use super::state::{StateFilter, ThreadState, field, record_id};
use super::store::Store;

/// The commands this slice decides, as `dispatch.rs` routes them.
pub const OWNED_COMMANDS: &[&str] = &["thread.fork", "thread.merge_back"];

pub fn decide(input: DecideInput<'_>) -> Option<Decided> {
    match input.command.type_tag() {
        "thread.fork" => Some(fork(input)),
        "thread.merge_back" => Some(merge_back(input)),
        _ => None,
    }
}

/// The thread whose aggregate `execute` loads into `RuntimePolicy::fork_source`.
pub fn source_thread_id(command: &ServerCommand) -> Option<ThreadId> {
    match command.type_tag() {
        "thread.fork" | "thread.merge_back" => command.opt_id_field("sourceThreadId").ok()?,
        _ => None,
    }
}

/// `dispatchWithReceipt`: a fork holds its source's lock around the target's,
/// except where that would invert the parent-before-side-chat order (a fork
/// onto an existing thread, or a side chat from a side chat), which dispatch
/// refuses anyway. A merge-back reads its source unlocked.
pub async fn holds_source_lock(
    store: &dyn Store,
    command: &ServerCommand,
    source: &ThreadId,
) -> bool {
    if command.type_tag() != "thread.fork" || source == command.thread_id() {
        return false;
    }
    let narrow = StateFilter {
        turn_item_run_ids: Some(Vec::new()),
        ..StateFilter::default()
    };
    let (Ok(source_state), Ok(target)) = (
        store.load_state(source, &narrow).await,
        store.load_state(command.thread_id(), &narrow).await,
    ) else {
        return false;
    };
    let Some(source_thread) = source_state.thread.as_ref() else {
        return false;
    };
    let side_chat_of_side_chat = command.field("sideChat") == Some(&Value::Bool(true))
        && source_thread.pointer("/lineage/sideChat") == Some(&Value::Bool(true));
    target.thread.is_none() && !side_chat_of_side_chat
}

fn refused(command: &ServerCommand, cause: impl Into<String>) -> Rejection {
    Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    }
    .caused(cause)
}

fn invalid(command: &ServerCommand) -> Rejection {
    Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    }
}

/// `OrchestratorProjectionError` for a thread `getThreadRecords` cannot find.
fn missing(thread_id: &ThreadId) -> Rejection {
    Rejection::Projection {
        thread_id: thread_id.clone(),
    }
    .caused(format!(
        "No orchestration projection exists for thread {thread_id}."
    ))
}

/// A JavaScript `value !== null` on a schema field, which an absent key passes.
fn not_null(record: &Value, name: &str) -> bool {
    record.get(name) != Some(&Value::Null)
}

/// The source aggregate `execute` loaded, and its thread row.
fn source<'a>(
    input: &DecideInput<'a>,
    id: &ThreadId,
) -> Result<(&'a ThreadState, &'a Value), Rejection> {
    let state = input
        .policy
        .fork_source
        .as_ref()
        .ok_or_else(|| missing(id))?;
    let thread = state.thread.as_ref().ok_or_else(|| missing(id))?;
    Ok((state, thread))
}

/// `refuseAboveDispatchModeLimit` with the limit narrowed to the ceiling
/// (`narrowToCeiling`). `RuntimePolicy` carries the limit's runtime mode only.
fn refuse_above_dispatch_mode_limit(
    input: &DecideInput<'_>,
    thread_id: &ThreadId,
    thread: &Value,
) -> Result<(), Rejection> {
    let Some(limit) = input.policy.dispatch_mode_limit else {
        return Ok(());
    };
    let limit = match input.policy.max_runtime_mode {
        Some(ceiling) if limit.is_above(Some(ceiling)) => ceiling,
        _ => limit,
    };
    let runtime = field(thread, "runtimeMode").and_then(RuntimeMode::parse);
    let interaction = field(thread, "interactionMode").and_then(InteractionMode::parse);
    if let (Some(runtime_mode), Some(interaction_mode)) = (runtime, interaction)
        && runtime_mode.is_above(Some(limit))
    {
        return Err(Rejection::ThreadAboveModeLimit {
            command_id: input.command.command_id().clone(),
            thread_id: thread_id.clone(),
            mode: ModeKind::Runtime,
            runtime_mode,
            interaction_mode,
        });
    }
    Ok(())
}

/// `command.createdAt ?? DateTime.now`, as the `DateTimeUtc` encodes back.
fn command_time(input: &DecideInput<'_>) -> Result<Timestamp, Rejection> {
    match input.command.field("createdAt") {
        None => Ok(input.now.clone()),
        Some(value) => value
            .as_str()
            .and_then(|text| text.parse::<jiff::Timestamp>().ok())
            .map(|parsed| Timestamp::new(parsed.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()))
            .ok_or_else(|| invalid(input.command)),
    }
}

/// `idAllocator.allocate.contextTransfer`.
fn transfer_id(input: &mut DecideInput<'_>, kind: &str, source: &str, target: &str) -> String {
    format!(
        "context-transfer:type:{}:source-thread:{}:target-thread:{}:{}",
        encode_id_component(kind),
        encode_id_component(source),
        encode_id_component(target),
        input.ids.next_id()
    )
}

/// The command's `sourcePoint`, checked against the three variants.
fn source_point<'a>(
    command: &'a ServerCommand,
) -> Result<(&'a str, &'a Map<String, Value>), Rejection> {
    let point = command
        .object_field("sourcePoint")
        .map_err(|_| invalid(command))?;
    let kind = point
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(command))?;
    let key = match kind {
        "latest_stable" => None,
        "run" => Some("runId"),
        "checkpoint" => Some("checkpointId"),
        _ => return Err(invalid(command)),
    };
    if key.is_some_and(|key| !point.get(key).is_some_and(Value::is_string)) {
        return Err(invalid(command));
    }
    Ok((kind, point))
}

fn ordinal(run: &Value) -> f64 {
    run.get("ordinal")
        .and_then(Value::as_f64)
        .unwrap_or(f64::NAN)
}

/// `runForSourcePoint`, with `latestStableRun`.
fn run_for_source_point<'a>(
    state: &'a ThreadState,
    kind: &str,
    point: &Map<String, Value>,
) -> Option<&'a Value> {
    let by_id = |id: Option<&str>| {
        state
            .runs
            .iter()
            .find(|run| id.is_some() && record_id(run) == id)
    };
    match kind {
        "latest_stable" => state
            .runs
            .iter()
            .filter(|run| status(run) == Some("completed") && not_null(run, "checkpointId"))
            .fold(None, |best: Option<&Value>, run| match best {
                Some(best) if ordinal(best) >= ordinal(run) => Some(best),
                _ => Some(run),
            }),
        "run" => by_id(point.get("runId").and_then(Value::as_str)),
        _ => {
            let checkpoint_id = point.get("checkpointId").and_then(Value::as_str);
            let checkpoint = state
                .checkpoints
                .iter()
                .find(|candidate| record_id(candidate) == checkpoint_id)?;
            by_id(field(checkpoint, "runId"))
        }
    }
}

/// `providerThreadForRun`.
fn provider_thread_for_run<'a>(state: &'a ThreadState, run: &Value) -> Option<&'a Value> {
    let id = field(run, "providerThreadId")?;
    state
        .provider_threads
        .iter()
        .find(|candidate| record_id(candidate) == Some(id))
}

/// `providerTurnForRun`, with `latestProviderTurnForAttempt`.
pub(crate) fn provider_turn_for_run<'a>(state: &'a ThreadState, run: &Value) -> Option<&'a Value> {
    let attempt = field(run, "activeAttemptId")?;
    let latest = state
        .provider_turns
        .iter()
        .filter(|turn| field(turn, "runAttemptId") == Some(attempt))
        .fold(None, |latest: Option<&Value>, turn| match latest {
            Some(latest)
                if ordinal(turn).partial_cmp(&ordinal(latest))
                    != Some(std::cmp::Ordering::Greater) =>
            {
                Some(latest)
            }
            _ => Some(turn),
        });
    if latest.is_some() {
        return latest;
    }
    let named = state
        .attempts
        .iter()
        .find(|candidate| record_id(candidate) == Some(attempt))
        .and_then(|attempt| field(attempt, "providerTurnId"))?;
    state
        .provider_turns
        .iter()
        .find(|turn| record_id(turn) == Some(named))
}

fn present(record: Option<&Value>, name: &str) -> Option<Value> {
    record
        .and_then(|record| record.get(name))
        .filter(|value| !value.is_null())
        .cloned()
}

/// `contextSourcePointForRun`.
fn context_source_point(state: &ThreadState, thread: &Value, run: &Value) -> Value {
    let mut point = Map::new();
    point.insert(
        "threadId".into(),
        thread.get("id").cloned().unwrap_or(Value::Null),
    );
    point.insert(
        "runId".into(),
        run.get("id").cloned().unwrap_or(Value::Null),
    );
    if let Some(checkpoint) = present(Some(run), "checkpointId") {
        point.insert("checkpointId".into(), checkpoint);
    }
    if let Some(reference) = present(provider_thread_for_run(state, run), "nativeThreadRef") {
        point.insert("providerThreadRef".into(), reference);
    }
    if let Some(reference) = present(provider_turn_for_run(state, run), "nativeTurnRef") {
        point.insert("providerTurnRef".into(), reference);
    }
    Value::Object(point)
}

/// `isForkableSourceRunStatus`: waiting means provider-finished with
/// checkpoint capture pending.
fn forkable(run: &Value) -> bool {
    matches!(
        status(run),
        Some("completed" | "waiting" | "failed" | "interrupted" | "cancelled")
    )
}

/// `forkableSourceRunStatusError`.
fn not_forkable(run: &Value) -> String {
    format!(
        "Fork source run {} is {}; in-progress and rolled-back runs cannot be forked.",
        record_id(run).unwrap_or("undefined"),
        status(run).unwrap_or("undefined")
    )
}

/// `orchestrationV2WorktreePending`.
fn worktree_pending(thread: &Value, runs: &[Value]) -> bool {
    let Some(latest) = latest_executed_run(runs) else {
        return false;
    };
    thread.get("worktreePath") == Some(&Value::Null)
        && matches!(status(latest), Some("preparing" | "failed" | "interrupted"))
        && latest.get("startedAt") == Some(&Value::Null)
        && latest.pointer("/workspacePreparation/type") == Some(&json!("worktree"))
}

/// `isListedThreadLineage`.
fn listed(lineage: Option<&Value>) -> bool {
    let lineage = lineage.unwrap_or(&Value::Null);
    field(lineage, "relationshipToParent") != Some("subagent")
        && lineage.get("sideChat") != Some(&Value::Bool(true))
        && lineage.get("workflowStep") != Some(&Value::Bool(true))
}

/// JavaScript's `\s`, which `String.prototype.trim` also strips.
fn js_space(ch: char) -> bool {
    matches!(ch,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `threadGroups.ts::groupName`: one line, at most 80 UTF-16 units, never empty.
fn group_name(title: &str) -> String {
    let mut collapsed = String::new();
    let mut in_run = false;
    for ch in title.chars() {
        if ch.is_control() || js_space(ch) {
            if !in_run {
                collapsed.push(' ');
            }
            in_run = true;
        } else {
            collapsed.push(ch);
            in_run = false;
        }
    }
    let mut name = String::new();
    let mut units = 0;
    for ch in collapsed.trim_matches(js_space).chars() {
        if units + ch.len_utf16() > 80 {
            break;
        }
        units += ch.len_utf16();
        name.push(ch);
    }
    let name = name.trim_matches(js_space);
    if name.is_empty() {
        "Thread group".to_owned()
    } else {
        name.to_owned()
    }
}

/// `newGroupFor`: a new group for an ungrouped listed thread and its fork.
fn new_group_for(input: &mut DecideInput<'_>, thread: &Value) -> Option<Value> {
    let unset = |name: &str| thread.get(name).is_none_or(Value::is_null);
    if !(listed(thread.get("lineage")) && unset("delegatedFrom") && unset("workflowRun")) {
        return None;
    }
    let title = field(thread, "title").unwrap_or_default();
    Some(json!({"id": input.ids.next_id(), "name": group_name(title)}))
}

fn event(
    input: &mut DecideInput<'_>,
    thread_id: &str,
    instance: Option<&str>,
    now: &Timestamp,
    kind: &str,
    payload: Value,
) -> DomainEvent {
    let mut base = super::event::EventBase::server(
        input.ids.next_event_id(),
        ThreadId::new(thread_id),
        now.clone(),
    );
    if let Some(instance) = instance {
        base = base.with_provider_instance(ProviderInstanceId::new(instance));
    }
    DomainEvent::new(
        base,
        EventKind::parse(kind).expect("a catalogued event"),
        payload,
    )
}

/// `dispatchThreadFork`.
fn fork(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let source_id: ThreadId = command
        .id_field("sourceThreadId")
        .map_err(|_| invalid(command))?;
    let target_id = command.thread_id().clone();
    let (source_state, source_thread) = source(&input, &source_id)?;
    refuse_above_dispatch_mode_limit(&input, &source_id, source_thread)?;
    if not_null(source_thread, "deletedAt") {
        return Err(refused(command, format!("Thread {source_id} was deleted.")));
    }
    let side_chat = command.field("sideChat") == Some(&Value::Bool(true));
    // `worktreeSetupTracker.workspaceIsHeld` holds a workspace only while this
    // process sets it up, and this server sets up no worktrees.
    if side_chat && worktree_pending(source_thread, &source_state.runs) {
        let workspace_status = if source_thread.get("worktreePath") == Some(&Value::Null) {
            "has no worktree yet"
        } else {
            "is still preparing its worktree"
        };
        return Err(refused(
            command,
            format!(
                "Thread {source_id} {workspace_status}. Start the side chat once its worktree is set up."
            ),
        ));
    }
    if input.state.thread.is_some() {
        return Err(Rejection::ThreadAlreadyExists {
            command_id: command.command_id().clone(),
            thread_id: target_id,
        });
    }
    let (kind, point) = source_point(command)?;
    let source_run = run_for_source_point(source_state, kind, point);
    // A side chat may open during the parent's first turn; it starts from a digest instead.
    if source_run.is_none() && !(side_chat && kind == "latest_stable") {
        return Err(refused(
            command,
            format!("No stable source run was found for fork source {kind}."),
        ));
    }
    if let Some(run) = source_run.filter(|run| !forkable(run)) {
        return Err(refused(command, not_forkable(run)));
    }
    let source_provider_thread =
        source_run.and_then(|run| provider_thread_for_run(source_state, run));
    let now = command_time(&input)?;
    let transfer_id = transfer_id(&mut input, "fork", source_id.as_str(), target_id.as_str());
    let groups_fork = !side_chat && input.policy.thread_groups_enabled;
    let source_group = source_thread.get("group").filter(|group| !group.is_null());
    let made_group = if groups_fork && source_group.is_none() {
        new_group_for(&mut input, source_thread)
    } else {
        None
    };
    let group = if groups_fork {
        source_group.cloned().or_else(|| made_group.clone())
    } else {
        None
    };

    // `ThreadForkService.plan`.
    let lineage = source_thread.get("lineage").unwrap_or(&Value::Null);
    if side_chat
        && (lineage.get("sideChat") == Some(&Value::Bool(true))
            || field(lineage, "relationshipToParent") == Some("subagent")
            || source_thread.get("delegatedFrom").is_some())
    {
        let cause = if lineage.get("sideChat") == Some(&Value::Bool(true)) {
            "A side chat cannot start another side chat."
        } else {
            "A subagent cannot start a side chat."
        };
        return Err(refused(command, cause));
    }
    let mut target = source_thread.as_object().cloned().unwrap_or_default();
    for key in ["delegatedFrom", "workflowRun", "handoff", "group"] {
        target.remove(key);
    }
    if let Some(group) = group {
        target.insert("group".into(), group);
    }
    // PR context follows the conversation; watching remains the source thread's responsibility.
    match source_thread.get("pullRequests").and_then(Value::as_array) {
        Some(links) => {
            let links = links
                .iter()
                .map(|link| {
                    let mut link = link.as_object().cloned().unwrap_or_default();
                    link.remove("watch");
                    Value::Object(link)
                })
                .collect();
            target.insert("pullRequests".into(), Value::Array(links));
        }
        None => {
            target.remove("pullRequests");
        }
    }
    let title = match command
        .opt_str_field("title")
        .map_err(|_| invalid(command))?
    {
        Some(title) => title.to_owned(),
        None => format!(
            "{} fork",
            field(source_thread, "title").unwrap_or("undefined")
        ),
    };
    let mut target_lineage = json!({
        "parentThreadId": source_id,
        "relationshipToParent": "fork",
        "rootThreadId": lineage.get("rootThreadId").cloned().unwrap_or(Value::Null),
    });
    if side_chat {
        target_lineage["sideChat"] = Value::Bool(true);
    }
    let forked_from = match source_run {
        Some(run) => json!({"type": "run", "threadId": source_id, "runId": run.get("id")}),
        None => Value::Null,
    };
    for (key, value) in [
        (
            "createdBy",
            command
                .body()
                .get("createdBy")
                .cloned()
                .unwrap_or(Value::Null),
        ),
        (
            "creationSource",
            command
                .body()
                .get("creationSource")
                .cloned()
                .unwrap_or(Value::Null),
        ),
        ("id", json!(target_id)),
        ("title", json!(title)),
        ("titleRegeneration", Value::Null),
        ("titleRenamed", Value::Bool(false)),
        ("activeProviderThreadId", Value::Null),
        ("lineage", target_lineage),
        ("forkedFrom", forked_from),
        ("createdAt", json!(now)),
        ("updatedAt", json!(now)),
        ("archivedAt", Value::Null),
        ("settledOverride", Value::Null),
        ("settledAt", Value::Null),
        ("snoozedUntil", Value::Null),
        ("snoozedAt", Value::Null),
        ("lastSnoozeWakeAt", Value::Null),
        ("pinnedAt", Value::Null),
        ("pinOrderKey", Value::Null),
        ("activeOrderKey", Value::Null),
        ("activeOrderAt", Value::Null),
        ("autoSettleDisabledAt", Value::Null),
        ("guestShare", Value::Null),
        ("lastVisitedAt", Value::Null),
        ("opens", Value::Null),
        ("deletedAt", Value::Null),
    ] {
        target.insert(key.into(), value);
    }
    let strong = source_provider_thread
        .and_then(|thread| thread.pointer("/nativeThreadRef/strength"))
        == Some(&json!("strong"));
    let mut transfer = Map::new();
    transfer.insert("id".into(), json!(transfer_id));
    transfer.insert("type".into(), json!("fork"));
    transfer.insert("sourceThreadId".into(), json!(source_id));
    transfer.insert("targetThreadId".into(), json!(target_id));
    transfer.insert(
        "sourcePoint".into(),
        match source_run {
            Some(run) => context_source_point(source_state, source_thread, run),
            None => json!({"threadId": source_id}),
        },
    );
    transfer.insert("basePoint".into(), Value::Null);
    let source_instance = source_run
        .and_then(|run| present(Some(run), "providerInstanceId"))
        .or_else(|| present(Some(source_thread), "providerInstanceId"));
    transfer.insert(
        "sourceProviderInstanceId".into(),
        source_instance.clone().unwrap_or(Value::Null),
    );
    // Only native forks retain this context; portable handoffs rebuild it.
    if source_run.is_some_and(|run| matches!(status(run), Some("completed" | "waiting")))
        && strong
        && let Some(usage) = source_run
            .and_then(|run| provider_turn_for_run(source_state, run))
            .and_then(|turn| turn.get("tokenUsage"))
    {
        transfer.insert("sourceTokenUsage".into(), usage.clone());
    }
    for (key, value) in [
        ("targetProviderInstanceId", Value::Null),
        ("targetRunId", Value::Null),
        ("status", json!("pending")),
        ("resolution", Value::Null),
        (
            "createdBy",
            command
                .body()
                .get("createdBy")
                .cloned()
                .unwrap_or(Value::Null),
        ),
        (
            "error",
            if strong {
                Value::Null
            } else {
                json!("Source provider thread does not expose a strong native thread ref.")
            },
        ),
        ("createdAt", json!(now)),
        ("updatedAt", json!(now)),
        ("consumedAt", Value::Null),
    ] {
        transfer.insert(key.into(), value);
    }

    let target_instance = field(source_thread, "providerInstanceId").map(str::to_owned);
    let mut plan = Plan::accepted();
    plan.events.push(event(
        &mut input,
        target_id.as_str(),
        target_instance.as_deref(),
        &now,
        "thread.created",
        Value::Object(target),
    ));
    if let Some(made_group) = made_group {
        let mut grouped = source_thread.clone();
        grouped["group"] = made_group;
        plan.events.push(event(
            &mut input,
            source_id.as_str(),
            target_instance.as_deref(),
            &now,
            "thread.tags-updated",
            grouped,
        ));
    }
    let transfer_instance = source_instance
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(target_instance);
    plan.events.push(event(
        &mut input,
        target_id.as_str(),
        transfer_instance.as_deref(),
        &now,
        "context-transfer.created",
        Value::Object(transfer),
    ));
    Ok(plan)
}

/// `dispatchThreadMergeBack`.
fn merge_back(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let source_id: ThreadId = command
        .id_field("sourceThreadId")
        .map_err(|_| invalid(command))?;
    let target_id = command.thread_id().clone();
    let (source_state, source_thread) = source(&input, &source_id)?;
    refuse_above_dispatch_mode_limit(&input, &source_id, source_thread)?;
    let target_state = input.state;
    let target_thread = target_state
        .thread
        .as_ref()
        .ok_or_else(|| missing(&target_id))?;
    let lineage = source_thread.get("lineage").unwrap_or(&Value::Null);
    if field(lineage, "relationshipToParent") != Some("fork")
        || field(lineage, "parentThreadId") != Some(target_id.as_str())
    {
        return Err(refused(
            command,
            format!("Thread {source_id} is not a fork of {target_id}."),
        ));
    }
    if not_null(source_thread, "deletedAt") {
        return Err(refused(command, format!("Thread {source_id} was deleted.")));
    }
    if not_null(target_thread, "deletedAt") || not_null(target_thread, "archivedAt") {
        return Err(refused(
            command,
            format!("Thread {target_id} is archived or deleted."),
        ));
    }
    // Queued runs cannot consume merge-back context.
    if target_state
        .runs
        .iter()
        .any(|run| is_active_run(run) || status(run) == Some("queued"))
    {
        return Err(refused(
            command,
            "Finish or stop the target thread's active work and clear its queue before merging back.",
        ));
    }
    let merge_back_for = |transfer: &&Value, from: Option<&str>| {
        field(transfer, "type") == Some("merge_back")
            && field(transfer, "status") == Some("pending")
            && field(transfer, "targetThreadId") == Some(target_id.as_str())
            && from.is_none_or(|from| field(transfer, "sourceThreadId") == Some(from))
    };
    if target_state.context_transfers.iter().any(|transfer| {
        merge_back_for(&transfer, None)
            && field(transfer, "sourceThreadId") != Some(source_id.as_str())
    }) {
        return Err(refused(
            command,
            format!(
                "Thread {target_id} already has pending context from another side chat or fork. Send a message there first."
            ),
        ));
    }
    let (kind, point) = source_point(command)?;
    let Some(source_run) = run_for_source_point(source_state, kind, point) else {
        return Err(refused(
            command,
            format!("No stable source run was found for merge-back source {kind}."),
        ));
    };
    if !matches!(status(source_run), Some("completed" | "waiting")) {
        return Err(refused(
            command,
            format!(
                "Merge-back source run {} is {}; only provider-finished runs are supported.",
                record_id(source_run).unwrap_or("undefined"),
                status(source_run).unwrap_or("undefined")
            ),
        ));
    }
    let Some(fork_transfer) = source_state
        .context_transfers
        .iter()
        .rev()
        .find(|transfer| {
            field(transfer, "type") == Some("fork")
                && field(transfer, "sourceThreadId") == Some(target_id.as_str())
                && field(transfer, "targetThreadId") == Some(source_id.as_str())
        })
    else {
        return Err(refused(
            command,
            format!("No fork transfer exists between {target_id} and {source_id}."),
        ));
    };
    let source_provider_thread = provider_thread_for_run(source_state, source_run);
    let now = command_time(&input)?;
    let transfer_id = transfer_id(
        &mut input,
        "merge_back",
        source_id.as_str(),
        target_id.as_str(),
    );
    let run_instance = field(source_run, "providerInstanceId").map(str::to_owned);
    let transfer = json!({
        "id": transfer_id,
        "type": "merge_back",
        "sourceThreadId": source_id,
        "targetThreadId": target_id,
        "sourcePoint": context_source_point(source_state, source_thread, source_run),
        "basePoint": fork_transfer.get("sourcePoint").cloned().unwrap_or(Value::Null),
        "sourceProviderInstanceId": source_run.get("providerInstanceId").cloned().unwrap_or(Value::Null),
        "targetProviderInstanceId": target_thread
            .pointer("/modelSelection/instanceId")
            .cloned()
            .unwrap_or(Value::Null),
        "targetRunId": null,
        "status": "pending",
        "resolution": null,
        "createdBy": command.body().get("createdBy").cloned().unwrap_or(Value::Null),
        "error": if source_provider_thread.is_none() {
            json!("Source merge-back run has no provider thread.")
        } else {
            Value::Null
        },
        "createdAt": now,
        "updatedAt": now,
        "consumedAt": null,
    });
    let mut plan = Plan::accepted();
    let superseded: Vec<Value> = target_state
        .context_transfers
        .iter()
        .filter(|transfer| merge_back_for(transfer, Some(source_id.as_str())))
        .cloned()
        .collect();
    for mut pending in superseded {
        pending["status"] = json!("superseded");
        pending["error"] = json!(format!("Superseded by merge-back transfer {transfer_id}."));
        pending["updatedAt"] = json!(now);
        plan.events.push(event(
            &mut input,
            target_id.as_str(),
            run_instance.as_deref(),
            &now,
            "context-transfer.updated",
            pending,
        ));
    }
    plan.events.push(event(
        &mut input,
        target_id.as_str(),
        run_instance.as_deref(),
        &now,
        "context-transfer.created",
        transfer,
    ));
    Ok(plan)
}
