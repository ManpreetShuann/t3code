//! The chat engine: the write side of `orchestration.*`.
//!
//! ID `ORCH-CORE`, Stage A of `tasks/RUST-ORCH-PLAN.md`. This wave ships the
//! types, the seams and the scaffold; the nine Stage-B slices fill in the
//! deciders, the outbox worker, the turn path and the subscriptions. Each
//! slice's file is already here as a compiling stub, so a Stage-B worker edits
//! only its own files. See `tasks/RUST-SWARM-ORCH-CORE.md`.
//!
//! The engine is its own family, separate from `services/orchestration`, which
//! was open decision 1 of the plan and is taken here (recorded in the task
//! log). `services/orchestration` owns `statev2.sqlite` and the 14 read
//! methods; the engine consumes it read-only through the [`store::Store`]
//! trait and edits none of its files. The cost is one line in
//! `services/mod.rs::route`, the same line every other family gets.
//!
//! # What this family answers today: nothing
//!
//! [`owns`] is the union of the slices' own `OWNED_TAGS`, all empty while they
//! are stubs, and `orchestration.dispatchCommand` additionally waits for
//! `dispatch::command_path_ready`. So [`dispatch`] returns `None` for every
//! tag, the RPC lane keeps sending each one to the handler that answers it
//! now, and the server's behaviour is exactly what it was. That is deliberate:
//! a scaffold that changed behaviour would make every Stage-B slice's first
//! task a regression hunt.
//!
//! A Stage-B worker turns its tag on by filling in its own file's
//! `OWNED_TAGS`, and a command slice by filling in its own `OWNED_COMMANDS`.
//! Nothing outside that worker's files changes, including this one.

pub mod active_interrupt_ack_sqlite;
pub mod active_interrupt_claim_sqlite;
mod attachment_claims;
pub mod assistant_text_sqlite;
pub mod bound_acp_actor;
pub mod bound_acp_app_handoff;
mod bound_acp_assistant_item;
pub mod bound_acp_begin;
mod bound_acp_continuation_checkpoint;
pub mod bound_acp_continuation_intake;
pub mod bound_acp_continuation_outcome;
pub mod bound_acp_continuation_prepare;
mod bound_acp_continuation_proof;
pub mod bound_acp_continuation_running;
pub mod bound_acp_continuation_start;
pub mod bound_acp_delivery;
pub mod bound_acp_dispatch;
#[cfg(unix)]
pub mod bound_acp_event_shell_reopen;
pub mod bound_acp_finalize;
pub mod bound_acp_http;
pub mod bound_acp_http_intake;
mod bound_acp_live_assistant_sqlite;
mod bound_acp_live_replay;
pub mod bound_acp_model_policy;
pub mod bound_acp_native_history;
pub mod bound_acp_original_bounded;
mod bound_acp_original_cursor;
mod bound_acp_original_dispatch;
#[cfg(all(test, unix))]
mod bound_acp_original_dispatch_tests;
pub mod bound_acp_original_history;
pub mod bound_acp_original_projects;
#[cfg(unix)]
mod bound_acp_original_shell;
pub mod bound_acp_owned_store;
pub mod bound_acp_progress_view;
pub mod bound_acp_project_wire;
pub mod bound_acp_retained_http;
mod bound_acp_retained_open;
mod bound_acp_retained_provenance;
pub mod bound_acp_retained_snapshot;
pub mod bound_acp_route_status;
pub mod bound_acp_run_outcome;
pub mod bound_acp_second_owner;
mod bound_acp_selected_enrollment;
pub mod bound_acp_selected_retained_snapshot;
pub mod bound_acp_session_sqlite;
pub mod bound_acp_start;
pub mod bound_acp_stop;
pub mod bound_acp_stop_begin;
pub mod bound_acp_stop_outcome;
#[cfg(unix)]
pub mod bound_acp_stopped_reopen_proof;
pub mod bound_acp_two_turn_history;
pub mod checkpoint_intent;
#[cfg(unix)]
mod client_thread_create;
#[cfg(unix)]
pub mod client_thread_create_intake;
pub mod command;
pub mod command_replay_sqlite;
pub mod commit;
pub mod completion_snapshot_sqlite;
mod continuation_checkpoint_sqlite;
pub mod continuation_outcome_sqlite;
pub mod continuation_plan;
mod continuation_proof_sqlite;
pub mod continuation_sqlite;
mod continuation_start_project_sqlite;
mod continuation_start_snapshot_sqlite;
mod continuation_terminal_scope_sqlite;
pub mod decider;
pub mod dispatch;
pub(crate) mod dormant_shell_owner;
pub mod acp_turn;
pub mod effect_worker;
#[cfg(unix)]
pub(crate) mod original_thread_labels;
pub(crate) use dormant_shell_owner::ReleasedRootLaunchWireIdentity;
pub(crate) mod dormant_shell_snapshot;
pub mod effect;
pub mod errors;
pub mod event;
pub mod fake;
pub mod first_send;
pub mod first_send_pristine_sqlite;
pub mod first_send_scoped_delivery;
pub mod first_send_sqlite;
pub mod ids;
pub mod ordinary_text_dispatch;
pub mod outbox;
pub mod outbox_sqlite;
pub mod plan;
pub mod project_active_interrupt_sqlite;
mod project_first_send_prompt_sqlite;
mod project_first_send_root_sqlite;
pub mod project_interrupt_result_sqlite;
pub mod project_preview;
pub mod project_provider_turn_sqlite;
pub mod project_run_completion_sqlite;
pub mod project_run_start_sqlite;
pub mod project_running_provider_turn_sqlite;
mod project_selected_thread_create;
pub mod project_session_binding_sqlite;
pub mod project_text_sqlite;
pub mod project_thread_lifecycle_sqlite;
pub mod projection_sqlite;
pub mod projector;
pub mod provider;
pub mod provider_registry;
pub mod provider_switch;
pub mod provider_turn_sqlite;
pub mod purge_sqlite;
mod thread_pull_requests;
pub mod queued_start;
pub mod reactor;
pub mod request_records;
pub mod root_launch_prepare;
pub mod run_completion;
pub mod run_completion_sqlite;
pub mod run_fence_sqlite;
pub mod run_start;
pub mod run_start_sqlite;
pub mod shell_replay_sqlite;
pub mod sqlite_store;
pub mod start_ack_sqlite;
pub mod start_claim_delivery_sqlite;
pub mod start_delivery_sqlite;
pub mod start_lease_guard;
pub mod start_snapshot_sqlite;
pub mod state;
pub mod store;
pub mod store_lifecycle_read_sqlite;
pub mod store_read_sqlite;
pub mod store_sqlite;
pub mod thread_create;
pub mod turn_item;
pub mod worker;

// Stage-B slices. Each one is a stub ORCH-CORE wrote and its own worker fills
// in; none of them is edited by another slice.
pub mod checkpoint;
pub mod command_output;
pub mod context_transfer;
pub mod decide_message;
pub mod decide_run;
pub mod decide_thread;
pub mod delegate;
pub mod fork;
pub mod guest;
pub mod handoff;
pub mod ingest;
pub mod interrupt_result;
pub mod launch;
pub mod prompt_suggestion;
pub mod search_stream;
pub mod session;
pub mod subscribe_shell;
pub mod subscribe_thread;
pub mod turn_control;
pub mod turn_start;
pub mod workflow;

use serde_json::Value;

use super::{Dispatch, ServiceContext};

/// `orchestration.dispatchCommand`, the one tag this module answers itself:
/// every one of the 80 commands arrives through it, so no single slice can own
/// it. The scope the original requires is `orchestration:operate`
/// (`auth/RpcAuthorization.ts` line 47).
pub const DISPATCH_COMMAND: &str = "orchestration.dispatchCommand";

/// The RPC tags every slice answers, in the order [`dispatch`] tries them.
/// Each entry is a slice's own constant, so this list names the slices once,
/// here, and never needs editing again.
const SLICE_TAGS: &[&[&str]] = &[
    launch::OWNED_TAGS,
    decide_run::OWNED_TAGS,
    handoff::OWNED_TAGS,
    workflow::OWNED_TAGS,
    subscribe_thread::OWNED_TAGS,
    subscribe_shell::OWNED_TAGS,
    command_output::OWNED_TAGS,
    prompt_suggestion::OWNED_TAGS,
    search_stream::OWNED_TAGS,
];

/// Whether this family answers `tag`.
///
/// The RPC lane needs this as a plain predicate on the tag: `answered_elsewhere`
/// in `auth/rpc/service_lane.rs` decides whether a request reaches `route` at
/// all, and it cannot wait on a dispatch. So a tag is owned only when the
/// slice behind it can answer every request that arrives under it, which is
/// why `DISPATCH_COMMAND` waits for every command slice rather than for one.
pub fn owns(tag: &str) -> bool {
    tag == DISPATCH_COMMAND || SLICE_TAGS.iter().any(|tags| tags.contains(&tag))
}

/// `None` for a tag this family does not own, as every family's dispatch does.
pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    if !owns(tag) {
        return None;
    }
    if tag == DISPATCH_COMMAND {
        return dispatch_command(ctx, payload).await;
    }
    // One slice at a time, each returning `None` for a tag it does not own,
    // so adding a slice's tag needs no table here.
    if let Some(reply) = launch::handle(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = decide_run::handle(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = handoff::handle(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = workflow::handle(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = subscribe_thread::handle(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = subscribe_shell::handle(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = command_output::handle(ctx, tag, payload).await {
        return Some(reply);
    }
    if let Some(reply) = prompt_suggestion::handle(ctx, tag, payload).await {
        return Some(reply);
    }
    search_stream::handle(ctx, tag, payload).await
}

/// The command path's RPC entry.
///
/// Decode first, then check the scope: that is the order the original's RPC
/// server uses, and `services/orchestration` already follows it. The decode is
/// strict against the original's own field lists ([`command`]), so a payload
/// the original's schema would refuse is refused here with the same
/// pre-handler defect the lane turns an `*InvalidPayload` tag into.
async fn dispatch_command(ctx: &ServiceContext, payload: &Value) -> Option<Dispatch> {
    const OPERATE: &str = "orchestration:operate";
    let command = match command::ServerCommand::decode_client(payload) {
        Ok(command) => command,
        Err(invalid) => return Some(Dispatch::Failure(invalid.to_wire())),
    };
    if !ctx.has_scope(OPERATE) {
        return Some(super::missing_scope(OPERATE));
    }
    let store = match sqlite_store::shared(&ctx.state_dir) {
        Ok(store) => store,
        Err(_) => {
            let failed = errors::Rejection::Dispatch {
                command_id: command.command_id().clone(),
                command_type: command.type_tag().to_owned(),
            };
            return Some(command_reply(&command, Err(failed)));
        }
    };
    let settings = super::settings::store::load(&ctx.state_dir)
        .ok()
        .map(|loaded| loaded.settings);
    let thread_groups_enabled = settings
        .as_ref()
        .and_then(|settings| settings.get("threadGroupsEnabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let starts_queue = matches!(
        command.type_tag(),
        "message.dispatch" | "queue.resume" | "queued-run.start"
    );
    let (command, project_workspace_root, claims) =
        match attachment_claims::intake(&ctx.state_dir, store.as_ref(), &command).await {
            Ok(checked) => checked,
            Err(rejection) => return Some(command_reply(&command, Err(rejection))),
        };
    let provider_instances = if matches!(
        command.type_tag(),
        "thread.model-selection.set"
            | "provider.switch"
            | "message.dispatch"
            | "queue.resume"
            | "queued-run.start"
            | "delegated_task.request"
            | "thread.pull-request-watch.sync"
    ) {
        super::provider_instances::load(&ctx.state_dir)
    } else {
        Default::default()
    };
    let projects = match decide_thread::project_rows(store.as_ref(), &command) {
        Ok(projects) => projects,
        Err(_) => {
            let failed = errors::Rejection::Dispatch {
                command_id: command.command_id().clone(),
                command_type: command.type_tag().to_owned(),
            };
            return Some(command_reply(&command, Err(failed)));
        }
    };
    let policy = decider::RuntimePolicy {
        acp_sessions: if command.type_tag() == "queued-message.promote-to-steer" {
            acp_turn::steering_sessions_for(&ctx.state_dir, command.thread_id()).await
        } else if matches!(command.type_tag(), "thread.stop" | "run.interrupt") {
            acp_turn::sessions_for(&ctx.state_dir, command.thread_id()).await
        } else {
            Vec::new()
        },
        granted_scopes: ctx.granted_scopes.clone(),
        thread_groups_enabled,
        provider_instances,
        project_workspace_root,
        projects,
        server_settings: settings.filter(|_| starts_queue),
        ..decider::RuntimePolicy::default()
    };
    let outcome = execute(store.as_ref(), &command, &policy).await;
    claims.settle(&outcome);
    if outcome.is_ok() {
        effect_worker::wake(&ctx.state_dir);
    }
    Some(command_reply(&command, outcome))
}

/// One command through the write path, under its thread's lock: replay a
/// known command id, else load the aggregate, decide and commit (or record the
/// refusal so a retry is refused the same way).
pub async fn execute(
    store: &dyn store::Store,
    command: &command::ServerCommand,
    policy: &decider::RuntimePolicy,
) -> Result<commit::DispatchResult, errors::Rejection> {
    let source = fork::source_thread_id(command)
        .or_else(|| request_records::target_thread_id(command));
    let source_lock = match &source {
        Some(source) if fork::holds_source_lock(store, command, source).await => {
            Some(thread_lock(source.as_str()))
        }
        _ => None,
    };
    let _source_guard = match &source_lock {
        Some(lock) => Some(lock.lock().await),
        None => None,
    };
    let lock = thread_lock(command.thread_id().as_str());
    let _guard = lock.lock().await;
    if let Some(replayed) = commit::replay(store, command).await? {
        if decide_message::queue_drain::drains_after(command) {
            drain_after_commit(store, command, policy).await;
        }
        return Ok(replayed);
    }
    // The run-end release can lag behind a new send; start the queue first so
    // the send waits behind it.
    let drained_policy;
    let policy = if decide_message::queue_drain::drains_before(command) {
        let drained = decide_message::queue_drain::start_next_queued_run(
            store,
            policy,
            command.thread_id(),
            &decide_message::queue_drain::options_for(command),
        )
        .await
        .map_err(|_| errors::Rejection::Projection {
            thread_id: command.thread_id().clone(),
        })?;
        if drained.settled() {
            drained_policy = decider::RuntimePolicy {
                queue_drain_settled: true,
                ..policy.clone()
            };
            &drained_policy
        } else {
            policy
        }
    } else {
        policy
    };
    let state = store
        .load_state(command.thread_id(), &state::StateFilter::default())
        .await
        .map_err(|_| errors::Rejection::Projection {
            thread_id: command.thread_id().clone(),
        })?;
    let with_source;
    let policy = match &source {
        Some(source) => {
            let loaded = store
                .load_state(source, &state::StateFilter::default())
                .await
                .map_err(|_| errors::Rejection::Projection {
                    thread_id: source.clone(),
                })?;
            with_source = decider::RuntimePolicy {
                fork_source: Some(loaded),
                ..policy.clone()
            };
            &with_source
        }
        None => policy,
    };
    let with_sequence;
    let policy = if command.type_tag() == "thread.pull-request.sync" {
        let sequence = store
            .latest_sequence(Some(command.thread_id()))
            .await
            .map_err(|_| errors::Rejection::Projection {
                thread_id: command.thread_id().clone(),
            })?;
        with_sequence = decider::RuntimePolicy {
            thread_sequence: Some(sequence),
            ..policy.clone()
        };
        &with_sequence
    } else {
        policy
    };
    let mut ids = ids::IdAllocator::random();
    let decided = dispatch::decide(decider::DecideInput {
        state: &state,
        command,
        now: ids::Timestamp::now(),
        ids: &mut ids,
        policy,
    });
    match decided {
        Some(Ok(plan)) if plan.events.is_empty() && !empty_plan_allowed(command) => {
            let rejection = errors::Rejection::Dispatch {
                command_id: command.command_id().clone(),
                command_type: command.type_tag().to_owned(),
            };
            commit::record_rejection(store, command, &rejection).await?;
            Err(rejection)
        }
        Some(Ok(plan)) => {
            let committed = commit::commit_command(store, command, plan).await?;
            if decide_message::queue_drain::drains_after(command) {
                drain_after_commit(store, command, policy).await;
            }
            Ok(committed)
        }
        // Not recorded, so the same command succeeds once its seam is ported.
        Some(Err(rejection @ errors::Rejection::Unsupported { .. })) => Err(rejection),
        Some(Err(rejection)) => {
            commit::record_rejection(store, command, &rejection).await?;
            Err(rejection)
        }
        None => Err(errors::Rejection::unported(
            command.command_id(),
            command.type_tag(),
        )),
    }
}

/// `startNextQueuedRun` once `queue.resume` or `queued-run.start` has
/// released the queue. The command has committed, so a drain that fails or
/// starts nothing leaves it as the original's does: answered, with the queue
/// waiting for the next trigger.
async fn drain_after_commit(
    store: &dyn store::Store,
    command: &command::ServerCommand,
    policy: &decider::RuntimePolicy,
) {
    let options = decide_message::queue_drain::options_for(command);
    if let Err(error) = decide_message::queue_drain::start_next_queued_run(
        store,
        policy,
        command.thread_id(),
        &options,
    )
    .await
    {
        eprintln!(
            "The queue did not start after {}: {error:?}",
            command.type_tag()
        );
    }
}

/// `dispatchCommandWithReceipt` fails a plan with no events ("Command produced
/// no domain events.") except for these commands, whose no-op is an answer.
fn empty_plan_allowed(command: &command::ServerCommand) -> bool {
    let flag = |name| command.field(name) == Some(&Value::Bool(true));
    match command.type_tag() {
        "thread.background-work.settle"
        | "thread.visit"
        | "thread.pull-request-watch.checks-reopen"
        | "thread.interrupt.unresponsive"
        | "thread.stop"
        | "subagent.stop"
        | "thread.guest-share.close"
        | "thread.group.set" => true,
        "delegated_task.completion-delivery.acknowledge" => {
            command.body().get("observedByRunId") == Some(&Value::Null)
        }
        "run.interrupt" => flag("allowAlreadySettled"),
        "thread.delete" => flag("onlyIfUnused"),
        _ => false,
    }
}

/// `Orchestrator`'s per-thread semaphore: a decision reads the aggregate it
/// commits against, so two commands on one thread never interleave.
fn thread_lock(thread_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    operation_lock(OperationKey::Thread(thread_id.to_owned()))
}

// Separate namespaces prevent a client-supplied thread id from aliasing
// the launch lock already held while a thread is being created.
#[derive(Hash, Eq, PartialEq)]
enum OperationKey {
    Thread(String),
    Launch(std::path::PathBuf, String),
}

fn operation_lock(key: OperationKey) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<OperationKey, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Drop locks nobody holds so the map does not grow with every thread.
    if locks.len() > 1024 {
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    }
    locks.entry(key).or_default().clone()
}

/// The reply `orchestration.dispatchCommand` sends, for either outcome.
///
/// The original's handler (`ws.ts` line 2020) answers
/// `OrchestrationV2DispatchCommandResult`, which is `{ sequence }` and nothing
/// else, and wraps every failure but `EnvironmentAuthorizationError` in
/// `OrchestrationV2DispatchCommandError` rather than putting the
/// `OrchestratorV2Error` itself on the wire. Both shapes live here, once, so
/// that no Stage-B slice has to re-derive them and none of them can drift:
/// a slice hands over its `Result` and is done.
pub fn command_reply(
    command: &command::ServerCommand,
    outcome: Result<commit::DispatchResult, errors::Rejection>,
) -> Dispatch {
    match outcome {
        Ok(result) => Dispatch::Success(serde_json::json!({ "sequence": result.sequence })),
        Err(rejection) => {
            Dispatch::Failure(rejection.to_dispatch_error(command.command_id(), command.type_tag()))
        }
    }
}

#[cfg(all(unix, test))]
mod root_launch_title_outbox;
