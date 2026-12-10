//! `thread.create`: `Orchestrator.dispatchThreadCreate`.
//!
//! The thread record is built field for field from the command, in the
//! original's key order so a stored payload reads the same either way.

use serde_json::{Map, Value, json};

use super::decider::DecideInput;
use super::errors::{CeilingRefusal, Rejection, RuntimeMode};
use super::event::{DomainEvent, EventKind};
use super::ids::ProviderInstanceId;
use super::plan::{Decided, Plan};

pub fn decide(mut input: DecideInput<'_>) -> Decided {
    let command = input.command;
    let refused = || Rejection::Dispatch {
        command_id: command.command_id().clone(),
        command_type: command.type_tag().to_owned(),
    };
    // Tombstones reserve their ids too; recreating one would overwrite its history.
    if input.state.thread.is_some() {
        return Err(Rejection::ThreadAlreadyExists {
            command_id: command.command_id().clone(),
            thread_id: command.thread_id().clone(),
        });
    }
    let field = |name: &str| command.field(name).cloned();
    let required = |name: &str| field(name).ok_or_else(refused);
    // `branch` and `worktreePath` are `NullOr`: present, possibly null.
    let nullable = |name: &str| command.body().get(name).cloned().ok_or_else(refused);
    let model_selection = required("modelSelection")?;
    let instance_id = model_selection
        .get("instanceId")
        .and_then(Value::as_str)
        .ok_or_else(refused)?
        .to_owned();
    // `runtimeModeCeilingRefusal` over the `thread.created` event.
    if let Some(ceiling) = input.policy.max_runtime_mode
        && let Some(mode) = field("runtimeMode")
            .as_ref()
            .and_then(Value::as_str)
            .and_then(RuntimeMode::parse)
        && mode.is_above(Some(ceiling))
    {
        return Err(Rejection::RuntimeModeAboveCeiling {
            command_id: command.command_id().clone(),
            thread_id: command.thread_id().clone(),
            refused: CeilingRefusal::Mode,
            runtime_mode: mode,
            max_runtime_mode: ceiling,
            organization: input.policy.organization.clone(),
        });
    }
    let thread_id = command.thread_id().as_str().to_owned();
    let now = json!(input.now);

    let mut thread = Map::new();
    thread.insert("createdBy".into(), required("createdBy")?);
    thread.insert("creationSource".into(), required("creationSource")?);
    thread.insert("id".into(), json!(thread_id));
    thread.insert("projectId".into(), required("projectId")?);
    thread.insert("title".into(), required("title")?);
    if field("titleRenamed") == Some(Value::Bool(true)) {
        thread.insert("titleRenamed".into(), json!(true));
    }
    thread.insert("providerInstanceId".into(), json!(instance_id));
    thread.insert("modelSelection".into(), model_selection);
    thread.insert("runtimeMode".into(), required("runtimeMode")?);
    thread.insert("interactionMode".into(), required("interactionMode")?);
    thread.insert("branch".into(), nullable("branch")?);
    thread.insert("worktreePath".into(), nullable("worktreePath")?);
    if let Some(overrides) = field("toolOverrides") {
        thread.insert("toolOverrides".into(), overrides);
    }
    if input.policy.thread_groups_enabled
        && let Some(group) = field("group")
    {
        thread.insert("group".into(), group);
    }
    thread.insert("activeProviderThreadId".into(), Value::Null);
    thread.insert("pullRequests".into(), json!([]));
    let link_origin = field("linkOrigin");
    if let Some(origin) = &link_origin {
        thread.insert("linkOrigin".into(), origin.clone());
        // Only stamped work names a remote parent, so a client cannot claim one.
        if let Some(delegated) = field("delegatedFrom") {
            thread.insert("delegatedFrom".into(), delegated);
        }
    }
    let workflow_run = field("workflowRun");
    if let Some(run) = &workflow_run {
        thread.insert("workflowRun".into(), run.clone());
    }
    let mut lineage = json!({
        "parentThreadId": null,
        "relationshipToParent": null,
        "rootThreadId": thread_id,
    });
    if workflow_run.is_some() {
        lineage["workflowStep"] = json!(true);
    }
    thread.insert("lineage".into(), lineage);
    thread.insert("forkedFrom".into(), Value::Null);
    thread.insert("createdAt".into(), now.clone());
    thread.insert("updatedAt".into(), now);
    for name in [
        "archivedAt",
        "settledOverride",
        "settledAt",
        "snoozedUntil",
        "snoozedAt",
        "lastVisitedAt",
        "deletedAt",
    ] {
        thread.insert(name.into(), Value::Null);
    }

    let base = input
        .base()
        .with_provider_instance(ProviderInstanceId::new(instance_id));
    let event = DomainEvent::new(
        base,
        EventKind::parse("thread.created").expect("declared event"),
        Value::Object(thread),
    );
    Ok(Plan::accepted().with_event(event))
}
