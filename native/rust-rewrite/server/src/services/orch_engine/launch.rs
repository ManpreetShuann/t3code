//! `orchestration.launchThread`: creates or resumes a thread, dispatches its
//! first message and answers its projection.
//!
//! Ported from the `launchThread` handler (`ws.ts`) and
//! `ThreadLaunchService.launch`. Existing checkouts must be registered with
//! the project's repository and inside the server's workspace bounds.
//! A project folder that is not a git repository
//! turns a worktree request into a root launch, as `resolveClientWorkspaceStrategy`
//! does.
//!
//! The first message commits a run that waits in `preparing` (the original's
//! `defer_start` dispatch), and `prepared-run.release` follows in the
//! background, as `schedulePreparation` forks it. `message_dispatch.rs` does not
//! port `defer_start`, so the run is decided as an immediate start and
//! [`defer_start`] rewrites that plan into the one `defer_start` produces; the
//! captured `orch-prepared-capture.json` preparing run pins the result.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};

use super::super::orchestration::decode::js_trim;
use super::super::orchestration::projection::{Projected, full_thread_projection};
use super::super::server_misc::invalid_payload;
use super::super::{Dispatch, ServiceContext, missing_scope, provider_instances};
use super::command::ServerCommand;
use super::commit::{self, DispatchResult};
use super::decider::{DecideInput, RuntimePolicy};
use super::errors::{Invalid, Rejection};
use super::event::DomainEvent;
use super::ids::{CommandId, IdAllocator, ThreadId, Timestamp};
use super::plan::Plan;
use super::provider_switch::decode_selection;
use super::sqlite_store::{self, SqliteEngineStore};
use super::state::{StateFilter, field};
use super::store::{ReceiptStatus, Store};

const LAUNCH: &str = "orchestration.launchThread";
const OPERATE: &str = "orchestration:operate";

/// The RPC tags this slice answers.
pub const OWNED_TAGS: &[&str] = &[LAUNCH];

pub async fn handle(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    if tag != LAUNCH {
        return None;
    }
    let input = match Input::decode(payload) {
        Ok(input) => input,
        Err(Invalid(message)) => return Some(invalid_payload(tag, message)),
    };
    if !ctx.has_scope(OPERATE) {
        return Some(missing_scope(OPERATE));
    }
    Some(match launch(ctx, &input).await {
        Ok(result) => Dispatch::Success(result),
        Err(error) => Dispatch::Failure(error),
    })
}

/// `OrchestrationV2ThreadLaunchInput`, with `ws.ts`'s defaults applied.
struct Input {
    command_id: String,
    creation_source: String,
    thread_id: Option<String>,
    reuse_existing_thread: bool,
    project_id: String,
    title: String,
    generate_title: bool,
    model_selection: Value,
    runtime_mode: String,
    interaction_mode: String,
    workspace_strategy: Value,
    group: Option<Value>,
    initial_message: Option<InitialMessage>,
}

struct InitialMessage {
    message_id: Option<String>,
    text: String,
    context: Option<Value>,
    attachments: Value,
}

fn invalid(what: &str) -> Invalid {
    Invalid(format!("launchThread: {what}"))
}

/// A branded identifier or `TrimmedNonEmptyString`: trimmed, then non-empty.
fn trimmed(object: &Map<String, Value>, key: &str) -> Result<String, Invalid> {
    optional_trimmed(object, key)?.ok_or_else(|| invalid(&format!("`{key}` is required")))
}

fn optional_trimmed(object: &Map<String, Value>, key: &str) -> Result<Option<String>, Invalid> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(text)) if !js_trim(text).is_empty() => {
            Ok(Some(js_trim(text).to_owned()))
        }
        Some(_) => Err(invalid(&format!("`{key}` must be a non-empty string"))),
    }
}

fn optional_flag(object: &Map<String, Value>, key: &str) -> Result<bool, Invalid> {
    match object.get(key) {
        None => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(invalid(&format!("`{key}` must be a boolean"))),
    }
}

impl Input {
    fn decode(payload: &Value) -> Result<Self, Invalid> {
        let object = payload
            .as_object()
            .ok_or_else(|| invalid("the payload is an object"))?;
        let creation_source = match object.get("creationSource") {
            None => "web".to_owned(),
            Some(Value::String(source))
                if matches!(
                    source.as_str(),
                    "web" | "mobile" | "mcp" | "provider" | "server"
                ) =>
            {
                source.clone()
            }
            Some(_) => return Err(invalid("`creationSource` is not a creation source")),
        };
        let model_selection = object
            .get("modelSelection")
            .and_then(decode_selection)
            .ok_or_else(|| invalid("`modelSelection` is not a model selection"))?;
        let runtime_mode = match object.get("runtimeMode").and_then(Value::as_str) {
            Some(mode) if super::errors::RuntimeMode::parse(mode).is_some() => mode.to_owned(),
            _ => return Err(invalid("`runtimeMode` is not a runtime mode")),
        };
        let interaction_mode = match object.get("interactionMode").and_then(Value::as_str) {
            Some(mode) if super::errors::InteractionMode::parse(mode).is_some() => mode.to_owned(),
            _ => return Err(invalid("`interactionMode` is not an interaction mode")),
        };
        let initial_message = match object.get("initialMessage") {
            None => None,
            Some(Value::Object(message)) => Some(InitialMessage {
                message_id: optional_trimmed(message, "messageId")?,
                text: match message.get("text") {
                    Some(Value::String(text)) => text.clone(),
                    _ => return Err(invalid("`initialMessage.text` must be a string")),
                },
                context: message.get("context").filter(|c| c.is_object()).cloned(),
                attachments: match message.get("attachments") {
                    Some(attachments @ Value::Array(_)) => attachments.clone(),
                    _ => return Err(invalid("`initialMessage.attachments` must be an array")),
                },
            }),
            Some(_) => return Err(invalid("`initialMessage` must be an object")),
        };
        Ok(Self {
            command_id: trimmed(object, "commandId")?,
            creation_source,
            thread_id: optional_trimmed(object, "threadId")?,
            reuse_existing_thread: optional_flag(object, "reuseExistingThread")?,
            project_id: trimmed(object, "projectId")?,
            title: trimmed(object, "title")?,
            generate_title: optional_flag(object, "generateTitle")?,
            model_selection,
            runtime_mode,
            interaction_mode,
            workspace_strategy: decode_strategy(object.get("workspaceStrategy"))?,
            group: object
                .get("group")
                .filter(|group| !group.is_null())
                .cloned(),
            initial_message,
        })
    }
}

/// `OrchestrationV2ThreadLaunchWorkspaceStrategy`.
fn decode_strategy(value: Option<&Value>) -> Result<Value, Invalid> {
    let object = value
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("`workspaceStrategy` is required"))?;
    let mut strategy = Map::new();
    let kind = object
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    strategy.insert("type".into(), json!(kind));
    let mut copy = |key: &str, required: bool| -> Result<(), Invalid> {
        match optional_trimmed(object, key)? {
            Some(text) => {
                strategy.insert(key.into(), json!(text));
                Ok(())
            }
            None if required => Err(invalid(&format!("`workspaceStrategy.{key}` is required"))),
            None => Ok(()),
        }
    };
    match kind {
        "root" => copy("branch", false)?,
        "existing_worktree" => {
            copy("worktreePath", true)?;
            copy("branch", false)?;
        }
        "worktree" => {
            copy("baseRef", true)?;
            copy("branch", false)?;
            if let Some(origin) = object.get("startFromOrigin") {
                let Value::Bool(origin) = origin else {
                    return Err(invalid("`workspaceStrategy.startFromOrigin` is a boolean"));
                };
                strategy.insert("startFromOrigin".into(), json!(origin));
            }
            if let Some(repositories) = object.get("repositories") {
                if !repositories.is_array() {
                    return Err(invalid("`workspaceStrategy.repositories` is an array"));
                }
                strategy.insert("repositories".into(), repositories.clone());
            }
        }
        _ => {
            return Err(invalid(
                "`workspaceStrategy.type` is not a workspace strategy",
            ));
        }
    }
    Ok(Value::Object(strategy))
}

/// `OrchestrationV2ThreadLaunchError` around a `ThreadLaunchError`, as `ws.ts`
/// builds it and the contracts' codec encodes it (`tools/capture-launch-errors.mjs`).
fn failed(input: &Input, operation: &str, cause: Value, thread_id_taken: bool) -> Value {
    let mut error = json!({
        "_tag": "OrchestrationV2ThreadLaunchError",
        "commandId": input.command_id,
        "projectId": input.project_id,
        "message": "Failed to launch thread",
        "cause": {
            "name": "ThreadLaunchError",
            "message": format!(
                "Thread launch {} failed during {operation}.",
                input.command_id
            ),
            "cause": cause,
        },
    });
    if thread_id_taken {
        error["threadIdTaken"] = json!(true);
    }
    error
}

/// A `Schema.Defect` for an orchestrator refusal.
fn defect(rejection: &Rejection) -> Value {
    let mut value = json!({"name": rejection.tag(), "message": rejection.message()});
    if let Rejection::Caused { cause, .. } = rejection {
        value["cause"] = json!(cause);
    }
    value
}

/// `ThreadManagementProviderInstanceDisabledError`, which `ws.ts` carries with
/// its own message rather than "Failed to launch thread".
fn disabled(input: &Input, instance_id: &str) -> Value {
    let message = format!(
        "Provider instance \"{instance_id}\" is disabled for project {}.",
        input.project_id
    );
    json!({
        "_tag": "OrchestrationV2ThreadLaunchError",
        "commandId": input.command_id,
        "projectId": input.project_id,
        "message": message,
        "cause": {"name": "ThreadManagementProviderInstanceDisabledError", "message": message},
    })
}

/// `ThreadLaunchService.launch`.
async fn launch(ctx: &ServiceContext, input: &Input) -> Result<Value, Value> {
    let unavailable = |operation, cause: &str| failed(input, operation, json!(cause), false);
    let store = sqlite_store::shared(&ctx.state_dir)
        .map_err(|_| unavailable("resolve-project", "Project not found."))?;
    let root = project_root(&store, &input.project_id)
        .map_err(|_| unavailable("resolve-project", "Project not found."))?;

    // `resolveClientWorkspaceStrategy`, then `launch`'s own Scratch normalisation
    // (this server keeps no managed folders, so there is none).
    let mut strategy = input.workspace_strategy.clone();
    if let Some(root) = &root
        && field(&strategy, "type") == Some("worktree")
        && strategy
            .get("repositories")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        && is_git_repository(Path::new(root)).await == Some(false)
    {
        strategy = json!({"type": "root"});
    }

    let Some(root) = root else {
        return Err(unavailable("resolve-project", "Project not found."));
    };
    if input.reuse_existing_thread && input.thread_id.is_none() {
        return Err(unavailable(
            "update-thread",
            "Reusing an existing thread requires a thread id.",
        ));
    }

    // Resolve a retried launch under the same lock as thread allocation.
    // A caller may omit threadId, so locking only the new thread is too late.
    let reservation = super::operation_lock(super::OperationKey::Launch(
        ctx.state_dir.clone(),
        input.command_id.clone(),
    ));
    let _reservation = reservation.lock().await;
    let command_id = CommandId::new(&input.command_id);
    let launch_receipt = store
        .receipt(&command_id)
        .await
        .map_err(|_| unavailable("read-receipt", "Failed to read the command receipt."))?;
    let instance_id = field(&input.model_selection, "instanceId").unwrap_or_default();
    if launch_receipt.is_none() {
        let settings = super::super::settings::store::load(&ctx.state_dir)
            .map(|loaded| loaded.settings)
            .unwrap_or_default();
        if !provider_instances::project_instance_enabled(&settings, &input.project_id, instance_id)
        {
            return Err(disabled(input, instance_id));
        }
    }

    let reusable = match &launch_receipt {
        Some(receipt)
            if input.thread_id.is_none()
                && receipt.status == ReceiptStatus::Accepted
                && receipt.command_type == "thread.create" =>
        {
            Some(receipt.thread_id.as_str().to_owned())
        }
        _ => None,
    };
    let thread_id = input
        .thread_id
        .clone()
        .or(reusable.clone())
        .unwrap_or_else(|| allocate_thread(&input.project_id));

    if reusable.is_some() {
        match thread_project(&store, &thread_id) {
            Ok(Some(project)) if project == input.project_id => {}
            Ok(Some(_)) => {
                return Err(failed(
                    input,
                    "resolve-project",
                    json!("Project identity changed."),
                    false,
                ));
            }
            _ => {
                return Err(failed(
                    input,
                    "create-thread",
                    json!("Thread not found."),
                    false,
                ));
            }
        }
    }
    if input.reuse_existing_thread && launch_receipt.is_none() {
        validate_reusable_thread(&store, input, &thread_id)?;
    }

    let (worktree, branch) = match field(&strategy, "type") {
        Some("root") => {
            let branch = match field(&strategy, "branch") {
                Some(branch) => json!(branch),
                None => json!(current_branch(Path::new(&root)).await),
            };
            (Value::Null, branch)
        }
        Some("existing_worktree") if !input.reuse_existing_thread => {
            let invalid = || {
                unavailable(
                    "provision-worktree",
                    "Select a registered project worktree with its current branch.",
                )
            };
            let path = field(&strategy, "worktreePath").ok_or_else(invalid)?;
            let checkout = super::super::vcs::bounded(ctx, path)
                .and_then(|path| path.canonicalize().ok())
                .filter(|path| path.is_dir())
                .ok_or_else(invalid)?;
            let path = checkout.to_str().ok_or_else(invalid)?;
            let registered = git(Path::new(&root), &["worktree", "list", "--porcelain", "-z"])
                .await
                .ok_or_else(invalid)?;
            if !registered
                .split('\0')
                .any(|line| line.strip_prefix("worktree ") == Some(path))
                || git(&checkout, &["rev-parse", "--show-toplevel"])
                    .await
                    .as_deref()
                    .and_then(|line| line.strip_suffix('\n'))
                    != Some(path)
            {
                return Err(invalid());
            }
            let branch = current_branch(&checkout).await;
            if field(&strategy, "branch")
                .is_some_and(|expected| branch.as_deref() != Some(expected))
            {
                return Err(invalid());
            }
            (json!(path), json!(branch))
        }
        Some("worktree")
            if !input.reuse_existing_thread
                && strategy
                    .get("repositories")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty) =>
        {
            (Value::Null, Value::Null)
        }
        _ => {
            return Err(unavailable(
                "provision-worktree",
                "Worktree launches require one repository and a new thread.",
            ));
        }
    };

    let message_id = input.initial_message.as_ref().map(|message| {
        message
            .message_id
            .clone()
            .unwrap_or_else(|| allocate_message(&thread_id))
    });
    let thread_groups_enabled = super::super::settings::store::load(&ctx.state_dir)
        .ok()
        .and_then(|loaded| {
            loaded
                .settings
                .get("threadGroupsEnabled")
                .and_then(Value::as_bool)
        })
        .unwrap_or(false);
    let policy = RuntimePolicy {
        granted_scopes: ctx.granted_scopes.clone(),
        thread_groups_enabled,
        provider_instances: provider_instances::load(&ctx.state_dir),
        project_workspace_root: Some(root.clone()),
        ..RuntimePolicy::default()
    };

    let initial = input.initial_message.as_ref().zip(message_id.as_deref());
    let claim_operation = if input.reuse_existing_thread {
        "update-thread"
    } else {
        "create-thread"
    };
    let claim = if input.reuse_existing_thread {
        json!({
            "type": "thread.metadata.update", "commandId": input.command_id,
            "threadId": thread_id, "expectedEmpty": true,
        })
    } else {
        let mut create = json!({
            "type": "thread.create", "commandId": input.command_id, "threadId": thread_id,
            "projectId": input.project_id, "title": input.title,
            "modelSelection": input.model_selection, "runtimeMode": input.runtime_mode,
            "interactionMode": input.interaction_mode, "branch": branch, "worktreePath": worktree,
            "createdBy": "user", "creationSource": input.creation_source,
        });
        if let Some(group) = &input.group {
            create["group"] = group.clone();
        }
        if let Some((message, message_id)) = initial {
            create["initialMessage"] = initial_message(input, message, message_id);
        }
        create
    };
    let claim = ServerCommand::decode_internal(&claim)
        .map_err(|Invalid(message)| failed(input, claim_operation, json!(message), false))?;
    let launch = LaunchContext {
        ctx,
        input,
        strategy: &strategy,
        root: &root,
    };
    let claimed = execute_preparing(&store, &claim, &policy, &launch, claim_operation).await?;

    match thread_project(&store, &thread_id) {
        Ok(Some(project)) if project == input.project_id => {}
        _ => {
            return Err(failed(
                input,
                "resolve-project",
                json!("Project identity changed."),
                false,
            ));
        }
    }

    let mut run_id = None;
    let mut message_sequence = None;
    let mut message_was_accepted = false;
    if let Some((message, message_id)) = initial {
        let mut accepted = claimed.clone();
        if !has_run(&claimed) {
            let message_command_id = format!("{}:initial-message", input.command_id);
            let receipt = store
                .receipt(&CommandId::new(&message_command_id))
                .await
                .map_err(|_| {
                    failed(
                        input,
                        "read-receipt",
                        json!("Failed to read the command receipt."),
                        false,
                    )
                })?;
            message_was_accepted = receipt.is_some();
            let mut dispatch = initial_message(input, message, message_id);
            let body = dispatch.as_object_mut().expect("an object");
            body.insert("type".into(), json!("message.dispatch"));
            body.insert("commandId".into(), json!(message_command_id));
            body.insert("threadId".into(), json!(thread_id));
            body.insert("modelSelection".into(), input.model_selection.clone());
            body.insert("dispatchMode".into(), json!({"type": "start_immediately"}));
            body.insert("createdBy".into(), json!("user"));
            body.insert("creationSource".into(), json!(input.creation_source));
            let command =
                ServerCommand::decode_internal(&dispatch).map_err(|Invalid(message)| {
                    failed(input, "dispatch-message", json!(message), false)
                })?;
            accepted =
                execute_preparing(&store, &command, &policy, &launch, "dispatch-message").await?;
        }
        message_was_accepted |= accepted.replayed;
        message_sequence = Some(accepted.sequence);
        run_id = created_run(&accepted);
        if run_id.is_none() {
            return Err(failed(
                input,
                "dispatch-message",
                json!("Initial message was accepted without a durable run."),
                false,
            ));
        }
    }

    // A fresh launch with no first message has no run to prepare; with one, a
    // retry prepares the run again only while it still waits.
    if let Some(run_id) = &run_id
        && reserve(&ctx.state_dir, &input.command_id)
    {
        tokio::spawn(prepare(
            ctx.state_dir.clone(),
            policy.clone(),
            input.command_id.clone(),
            thread_id.clone(),
            run_id.clone(),
        ));
    }

    let projection = store
        .read(|sql| full_thread_projection(sql, &thread_id))
        .ok()
        .and_then(|projected| match projected {
            Projected::Found(projection) => Some(projection),
            Projected::NotFound => None,
        })
        .ok_or_else(|| {
            failed(
                input,
                "create-thread",
                json!(format!(
                    "Failed to load orchestration V2 thread {thread_id}"
                )),
                false,
            )
        })?;
    let resumed = if input.initial_message.is_none() {
        launch_receipt.is_some() || claimed.replayed
    } else {
        message_was_accepted
    };
    let mut result = json!({"threadId": thread_id, "projection": projection, "resumed": resumed});
    if let Some(sequence) = message_sequence {
        result["sequence"] = json!(sequence);
    }
    Ok(result)
}

/// The `initialMessage` `ThreadLaunchService.launch` builds, without its
/// `workspaceStrategy`, which [`execute_preparing`] applies.
fn initial_message(input: &Input, message: &InitialMessage, message_id: &str) -> Value {
    let mut built = json!({
        "messageId": message_id, "text": message.text, "attachments": message.attachments,
    });
    if let Some(context) = &message.context {
        built["context"] = context.clone();
    }
    if input.generate_title {
        built["titleSeed"] = json!(input.title);
    }
    built
}

/// `validateReusableThread`.
fn validate_reusable_thread(
    store: &SqliteEngineStore,
    input: &Input,
    thread_id: &str,
) -> Result<(), Value> {
    let refused = |cause: &str| failed(input, "update-thread", json!(cause), false);
    let (project, thread, runs, messages) = store
        .read(|sql| {
            let thread = sql
                .query_row(
                    "SELECT project_id, payload_json FROM orchestration_v2_projection_threads
                     WHERE thread_id = ?1",
                    [thread_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let count = |table: &str| -> rusqlite::Result<i64> {
                sql.query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE thread_id = ?1"),
                    [thread_id],
                    |row| row.get(0),
                )
            };
            Ok(thread.map(|(project, thread)| {
                (
                    project,
                    thread,
                    count("orchestration_v2_projection_runs").unwrap_or(0),
                    count("orchestration_v2_projection_messages").unwrap_or(0),
                )
            }))
        })
        .ok()
        .flatten()
        .map(|(project, thread, runs, messages)| {
            (
                project,
                serde_json::from_str::<Value>(&thread).unwrap_or(Value::Null),
                runs,
                messages,
            )
        })
        .ok_or_else(|| refused(&format!("Thread {thread_id} was not found.")))?;
    let set = |name: &str| thread.get(name).is_some_and(|value| !value.is_null());
    if project != input.project_id
        || set("archivedAt")
        || set("deletedAt")
        || messages > 0
        || runs > 0
    {
        return Err(refused(
            "Only an empty active thread in the target project can change workspace during launch.",
        ));
    }
    Ok(())
}

/// `thread_id`'s project, whatever the thread's state.
fn thread_project(store: &SqliteEngineStore, thread_id: &str) -> Result<Option<String>, ()> {
    store
        .read(|sql| {
            Ok(sql
                .query_row(
                    "SELECT project_id FROM orchestration_v2_projection_threads
                     WHERE thread_id = ?1",
                    [thread_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })
        .map_err(|_| ())
}

/// `projects.getById`'s workspace root: `None` for a project that is gone.
fn project_root(store: &SqliteEngineStore, project_id: &str) -> Result<Option<String>, ()> {
    store
        .read(|sql| {
            Ok(sql
                .query_row(
                    "SELECT workspace_root FROM projection_projects
                     WHERE project_id = ?1 AND deleted_at IS NULL",
                    [project_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?)
        })
        .map_err(|_| ())
}

/// `ids.allocate.thread({ projectId })`.
fn allocate_thread(project_id: &str) -> String {
    format!(
        "thread:project:{}:{}",
        super::decide_run::prepared_run::encode(project_id),
        uuid::Uuid::new_v4()
    )
}

/// `ids.allocate.message({ threadId, ordinal: 1 })`.
fn allocate_message(thread_id: &str) -> String {
    format!(
        "message:thread:{}:ordinal:1:{}",
        super::decide_run::prepared_run::encode(thread_id),
        uuid::Uuid::new_v4()
    )
}

fn has_run(result: &DispatchResult) -> bool {
    created_run(result).is_some()
}

/// The id of the run the command's events created.
fn created_run(result: &DispatchResult) -> Option<String> {
    result
        .stored_events
        .iter()
        .find(|stored| stored.event.kind.as_str() == "run.created")
        .and_then(|stored| field(&stored.event.payload, "id"))
        .map(str::to_owned)
}

struct LaunchContext<'a> {
    ctx: &'a ServiceContext,
    input: &'a Input,
    strategy: &'a Value,
    root: &'a str,
}

impl LaunchContext<'_> {
    async fn provision(&self, command: &ServerCommand) -> Result<ServerCommand, Value> {
        let error = |cause| failed(self.input, "provision-worktree", cause, false);
        let mut payload = command.to_payload();
        let base = field(self.strategy, "baseRef").unwrap_or_default();
        let start = if self.strategy["startFromOrigin"] == true && !base.starts_with("origin/") {
            format!("origin/{base}")
        } else {
            base.to_owned()
        };
        let branch = field(self.strategy, "branch")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("t3/{}", uuid::Uuid::new_v4()));
        let request = json!({
            "cwd": self.root, "path": null, "refName": start,
            "newRefName": branch, "baseRefName": base,
        });
        match super::super::vcs::dispatch(self.ctx, "vcs.createWorktree", &request).await {
            Some(Dispatch::Success(reply)) => {
                payload["branch"] = reply["worktree"]["refName"].clone();
                payload["worktreePath"] = reply["worktree"]["path"].clone();
                ServerCommand::decode_internal(&payload)
                    .map_err(|Invalid(message)| error(json!(message)))
            }
            Some(Dispatch::Failure(cause)) => Err(error(cause)),
            _ => Err(error(json!("Worktree creation unavailable."))),
        }
    }
}

/// One command through the write path, as `execute` runs it, with a run it
/// starts held in `preparing` for `strategy` (`dispatchMode: defer_start`).
async fn execute_preparing(
    store: &SqliteEngineStore,
    command: &ServerCommand,
    policy: &RuntimePolicy,
    launch: &LaunchContext<'_>,
    operation: &str,
) -> Result<DispatchResult, Value> {
    let reject = |rejection: Rejection| {
        let taken = !launch.input.reuse_existing_thread
            && matches!(rejection, Rejection::ThreadAlreadyExists { .. });
        failed(launch.input, operation, defect(&rejection), taken)
    };
    let provision = operation == "create-thread" && launch.strategy["type"] == "worktree";
    let lock = super::thread_lock(command.thread_id().as_str());
    let _guard = lock.lock().await;
    if let Some(replayed) = commit::replay(store, command).await.map_err(reject)? {
        return Ok(replayed);
    }
    let state = store
        .load_state(command.thread_id(), &StateFilter::default())
        .await
        .map_err(|_| Rejection::Projection {
            thread_id: command.thread_id().clone(),
        })
        .map_err(reject)?;
    let mut ids = IdAllocator::random();
    let mut decide = |command: &ServerCommand| {
        super::dispatch::decide(DecideInput {
            state: &state,
            command,
            now: Timestamp::now(),
            ids: &mut ids,
            policy,
        })
    };
    // Validate before touching Git, then build all events (including the
    // initial message's thread snapshot) against the provisioned checkout.
    let mut decided = decide(command);
    let provisioned;
    let command = if provision && matches!(decided, Some(Ok(_))) {
        provisioned = launch.provision(command).await?;
        decided = decide(&provisioned);
        &provisioned
    } else {
        command
    };
    match decided {
        Some(Ok(mut plan)) => {
            defer_start(&mut plan, launch.strategy, &mut ids);
            commit::commit_command(store, command, plan)
                .await
                .map_err(reject)
        }
        Some(Err(rejection @ Rejection::Unsupported { .. })) => Err(reject(rejection)),
        Some(Err(rejection)) => {
            commit::record_rejection(store, command, &rejection)
                .await
                .map_err(reject)?;
            Err(reject(rejection))
        }
        None => Err(reject(Rejection::unported(
            command.command_id(),
            command.type_tag(),
        ))),
    }
}

/// What `dispatchMode: defer_start` changes in the plan of a run that starts
/// at once (`Orchestrator.ts`, the start branch of `dispatchMessage`): the run
/// waits in `preparing` with the strategy it waits for, its root node has no
/// checkpoint scope yet, a "Preparing workspace" item follows the user's
/// message, and no provider turn is requested until the release.
fn defer_start(plan: &mut Plan, strategy: &Value, ids: &mut IdAllocator) {
    let Some(created) = plan.events.iter().position(|event| {
        event.kind.as_str() == "run.created" && field(&event.payload, "status") == Some("starting")
    }) else {
        return;
    };
    let run_id = field(&plan.events[created].payload, "id")
        .unwrap_or_default()
        .to_owned();
    let root_id = field(&plan.events[created].payload, "rootNodeId")
        .unwrap_or_default()
        .to_owned();
    plan.events[created].payload["status"] = json!("preparing");
    plan.events[created].payload["workspacePreparation"] = strategy.clone();
    let of_run = |event: &DomainEvent| field(&event.payload, "runId") == Some(run_id.as_str());
    for event in &mut plan.events {
        if event.kind.as_str() == "node.updated" && field(&event.payload, "id") == Some(&root_id) {
            event.payload["checkpointScopeId"] = Value::Null;
        }
    }
    plan.events
        .retain(|event| !(event.kind.as_str() == "checkpoint-scope.created" && of_run(event)));
    let driver = plan
        .events
        .iter()
        .find(|event| event.kind.as_str() == "provider-thread.updated")
        .and_then(|event| field(&event.payload, "driver"))
        .unwrap_or_default()
        .to_owned();
    if let Some(user) = plan.events.iter().position(|event| {
        event.kind.as_str() == "turn-item.updated"
            && of_run(event)
            && field(&event.payload, "type") == Some("user_message")
    }) {
        let user_event = plan.events[user].clone();
        let item = &user_event.payload;
        let mut base = user_event.base.clone();
        base.id = ids.next_event_id();
        let now = item.get("startedAt").cloned().unwrap_or(Value::Null);
        let preparation = json!({
            "id": format!(
                "turn-item:provider:{}:native-item:{}",
                super::decide_run::prepared_run::encode(&driver),
                super::decide_run::prepared_run::encode(&format!("workspace-preparation:{run_id}"))
            ),
            "threadId": item["threadId"], "runId": item["runId"], "nodeId": item["nodeId"],
            "providerThreadId": item["providerThreadId"], "providerTurnId": null,
            "nativeItemRef": null, "parentItemId": null,
            "ordinal": item.get("ordinal").and_then(Value::as_u64).unwrap_or_default() + 1,
            "status": "running", "title": "Preparing workspace", "startedAt": now,
            "completedAt": null, "updatedAt": now, "type": "command_execution",
            "input": "Preparing workspace",
        });
        plan.events.insert(
            user + 1,
            DomainEvent::new(
                base,
                super::event::EventKind::parse("turn-item.updated").expect("declared event"),
                preparation,
            ),
        );
    }
    plan.effects.retain(|effect| {
        !(effect.request.kind.as_str() == "provider-turn.start"
            && effect.request.arguments.get("runId") == Some(&json!(run_id)))
    });
}

/// `reservePreparation`: one scheduled preparation per launch command, per
/// state directory (the original has one store per process).
fn reserve(state_dir: &Path, command_id: &str) -> bool {
    scheduled()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert((state_dir.to_owned(), command_id.to_owned()))
}

fn release_reservation(state_dir: &Path, command_id: &str) {
    scheduled()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&(state_dir.to_owned(), command_id.to_owned()));
}

fn scheduled() -> &'static Mutex<HashSet<(std::path::PathBuf, String)>> {
    static SCHEDULED: OnceLock<Mutex<HashSet<(std::path::PathBuf, String)>>> = OnceLock::new();
    SCHEDULED.get_or_init(Default::default)
}

/// `schedulePreparation` for a root launch: when the run still waits, release
/// it (`prepared-run.release`, `${commandId}:release`), or fail it
/// (`prepared-run.fail`, `${commandId}:fail`) when the release is refused.
async fn prepare(
    state_dir: std::path::PathBuf,
    policy: RuntimePolicy,
    command_id: String,
    thread_id: String,
    run_id: String,
) {
    let released = release(&state_dir, &policy, &command_id, &thread_id, &run_id).await;
    release_reservation(&state_dir, &command_id);
    if released.is_some() {
        super::effect_worker::wake(&state_dir);
    }
}

async fn release(
    state_dir: &Path,
    policy: &RuntimePolicy,
    command_id: &str,
    thread_id: &str,
    run_id: &str,
) -> Option<()> {
    let store = sqlite_store::shared(state_dir).ok()?;
    let state = store
        .load_state(&ThreadId::new(thread_id), &StateFilter::default())
        .await
        .ok()?;
    let waiting = state
        .runs
        .iter()
        .any(|run| field(run, "id") == Some(run_id) && field(run, "status") == Some("preparing"));
    if !waiting {
        return None;
    }
    let release = ServerCommand::decode_internal(&json!({
        "type": "prepared-run.release", "commandId": format!("{command_id}:release"),
        "threadId": thread_id, "runId": run_id,
    }))
    .ok()?;
    match super::execute(store.as_ref(), &release, policy).await {
        Ok(_) => Some(()),
        Err(rejection) => {
            let fail = ServerCommand::decode_internal(&json!({
                "type": "prepared-run.fail", "commandId": format!("{command_id}:fail"),
                "threadId": thread_id, "runId": run_id,
                "failure": {
                    "class": "validation_error",
                    "message": format!("Workspace preparation failed: {}", rejection.message()),
                    "code": null, "retryable": false,
                },
            }))
            .ok()?;
            super::execute(store.as_ref(), &fail, policy)
                .await
                .ok()
                .map(drop)
        }
    }
}

/// `git.currentBranch`: the checked-out branch, or none for a detached head, a
/// folder outside a repository or a git that cannot run.
async fn current_branch(cwd: &Path) -> Option<String> {
    let output = git(cwd, &["symbolic-ref", "--quiet", "HEAD"]).await?;
    output
        .trim()
        .strip_prefix("refs/heads/")
        .filter(|branch| !branch.is_empty())
        .map(str::to_owned)
}

/// `checkpointStore.isGitRepository`: `None` when git cannot answer.
async fn is_git_repository(cwd: &Path) -> Option<bool> {
    if !cwd.is_dir() {
        return Some(false);
    }
    let output = tokio::process::Command::new("git")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(cwd)
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(10), output)
        .await
        .ok()?
        .ok()?;
    Some(output.status.success())
}

async fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    if !cwd.is_dir() {
        return None;
    }
    let output = tokio::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(10), output)
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}
