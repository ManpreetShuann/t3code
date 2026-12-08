//! Plan the pinned first root workspace release from a complete private
//! preparing projection. This is not an outbox writer or provider grant.
//!
//! A future owner must reload and fence this projection on the same immediate
//! transaction as its release receipt, projections, and effect. Keep unwired
//! until the Start owner can consume release receipts without substituting a
//! synthetic message.dispatch receipt.

use std::path::Path;

use serde_json::{Value, json};

use super::{
    command::ServerCommand,
    effect::{EffectRequest, PendingEffect},
    errors::{Decoded, Invalid},
    event::{DomainEvent, EventBase, EventKind},
    ids::{
        CheckpointScopeId, CommandId, EffectId, IdAllocator, MessageId, NodeId, ProjectId,
        ProviderInstanceId, ProviderSessionId, ProviderThreadId, RunAttemptId, RunId, ThreadId,
        Timestamp,
    },
    state::{ThreadState, field, record_id},
};

/// Authoritative owner and admitted ledger identities, not release payload fields.
/// The cwd is already resolved/approved by the owning workspace policy.
pub struct RootLaunchPreparation<'a> {
    pub project: &'a ProjectId,
    pub thread: &'a ThreadId,
    pub launch: &'a CommandId,
    pub release: &'a CommandId,
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub root: &'a NodeId,
    pub message: &'a MessageId,
    pub provider_thread: &'a ProviderThreadId,
    pub provider_session: &'a ProviderSessionId,
    pub provider_instance: &'a ProviderInstanceId,
    pub checkpoint_scope: &'a CheckpointScopeId,
    pub cwd: &'a Path,
}

/// Inert plan for the current preparing state; cannot be delivered as an effect.
#[must_use]
pub struct RootLaunchReleasePlan {
    pub command: ServerCommand,
    pub events: [DomainEvent; 4],
    pub effect: PendingEffect,
}

const PREPARING: &str = "Preparing workspace";

pub fn plan_root_launch_release(
    snapshot: &ThreadState,
    scope: &RootLaunchPreparation<'_>,
    now: &Timestamp,
    ids: &mut IdAllocator,
) -> Decoded<RootLaunchReleasePlan> {
    let RootLaunchPreparation {
        project,
        thread,
        launch,
        release,
        run,
        attempt,
        root,
        message,
        provider_thread,
        provider_session,
        provider_instance,
        checkpoint_scope,
        cwd,
    } = *scope;
    let instance = provider_instance.as_str();
    let run_id = run.as_str();
    let root_id = root.as_str();
    let thread_id = thread.as_str();
    let native_id = provider_thread.as_str();
    let message_id = message.as_str();
    let clock = instant(now.as_str()).ok_or_else(refused)?;
    let directory = cwd
        .to_str()
        .filter(|s| entity(s, 4096))
        .ok_or_else(refused)?;
    if !cwd.is_absolute()
        || release == launch
        || ![
            project.as_str(),
            thread_id,
            launch.as_str(),
            release.as_str(),
            run_id,
            attempt.as_str(),
            root_id,
            message_id,
            native_id,
            provider_session.as_str(),
            checkpoint_scope.as_str(),
        ]
        .into_iter()
        .all(|id| entity(id, 512))
        || !slug(instance)
        || instant(snapshot.updated_at.as_str()).is_none_or(|updated| updated > clock)
        || [
            &snapshot.provider_turns,
            &snapshot.provider_sessions,
            &snapshot.subagents,
            &snapshot.runtime_requests,
            &snapshot.plans,
            &snapshot.checkpoint_scopes,
            &snapshot.checkpoints,
            &snapshot.context_handoffs,
            &snapshot.context_transfers,
        ]
        .into_iter()
        .any(|rows| !rows.is_empty())
    {
        return Err(refused());
    }

    let app = snapshot.thread.as_ref().ok_or_else(refused)?;
    let run_row = one(&snapshot.runs, run_id)?;
    let attempt_row = one(&snapshot.attempts, attempt.as_str())?;
    let node = one(&snapshot.nodes, root_id)?;
    let provider = one(&snapshot.provider_threads, native_id)?;
    let prompt = one(&snapshot.messages, message_id)?;
    let [user_item, preparation] = snapshot.turn_items.as_slice() else {
        return Err(refused());
    };
    let model = &run_row["modelSelection"];
    let source = field(prompt, "creationSource");
    if !matches_fields(
        app,
        &[
            ("id", thread_id),
            ("projectId", project.as_str()),
            ("providerInstanceId", instance),
            ("runtimeMode", "approval-required"),
        ],
    ) || !matches!(field(app, "interactionMode"), Some("default" | "plan"))
        || !nulls(app, &["archivedAt", "deletedAt", "worktreePath", "branch"])
        || !absent(
            app,
            &[
                "forkedFrom",
                "handoff",
                "linkOrigin",
                "workflowRun",
                "delegatedFrom",
            ],
        )
        || field(app, "activeProviderThreadId").is_some_and(|id| id != native_id)
        || app.get("lineage").is_some_and(|lineage| {
            field(lineage, "rootThreadId") != Some(thread_id)
                || !nulls(lineage, &["parentThreadId", "relationshipToParent"])
                || !absent(lineage, &["sideChat"])
        })
        || !matches_fields(
            run_row,
            &[
                ("threadId", thread_id),
                ("providerInstanceId", instance),
                ("providerThreadId", native_id),
                ("userMessageId", message_id),
                ("rootNodeId", root_id),
                ("activeAttemptId", attempt.as_str()),
                ("status", "preparing"),
            ],
        )
        || run_row["ordinal"].as_u64() != Some(1)
        || run_row["workspacePreparation"] != json!({"type":"root"})
        || !nulls(
            run_row,
            &[
                "startedAt",
                "completedAt",
                "checkpointId",
                "contextHandoffId",
                "queuePosition",
            ],
        )
        || !absent(
            run_row,
            &[
                "output",
                "outputSchema",
                "delegatedCompletion",
                "delegatedTaskId",
                "restartContinuationOfRunId",
                "usageLimitContinuationOfRunId",
                "manualContinuationOfRunId",
                "sourcePlanRef",
            ],
        )
        || model.as_object().is_none_or(|map| map.len() != 2)
        || field(model, "instanceId") != Some(instance)
        || !field(model, "model").is_some_and(|model| entity(model, 512))
        || !matches_fields(
            attempt_row,
            &[
                ("runId", run_id),
                ("rootNodeId", root_id),
                ("providerInstanceId", instance),
                ("providerThreadId", native_id),
                ("status", "pending"),
                ("reason", "initial"),
            ],
        )
        || attempt_row["attemptOrdinal"].as_u64() != Some(1)
        || !nulls(attempt_row, &["providerTurnId", "startedAt", "completedAt"])
        || !absent(attempt_row, &["nativeThreadId", "startedModes"])
        || !matches_fields(
            node,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("rootNodeId", root_id),
                ("providerThreadId", native_id),
                ("kind", "root_turn"),
                ("status", "pending"),
            ],
        )
        || node["countsForRun"].as_bool() != Some(true)
        || !nulls(
            node,
            &[
                "parentNodeId",
                "providerTurnId",
                "nativeItemRef",
                "runtimeRequestId",
                "checkpointScopeId",
                "startedAt",
                "completedAt",
            ],
        )
        || !matches_fields(
            provider,
            &[
                ("appThreadId", thread_id),
                ("driver", "acp"),
                ("providerInstanceId", instance),
                ("status", "not_loaded"),
            ],
        )
        || !nulls(
            provider,
            &[
                "nativeThreadRef",
                "ownerNodeId",
                "nativeConversationHeadRef",
                "forkedFrom",
            ],
        )
        || field(provider, "providerSessionId") != Some(provider_session.as_str())
        || provider["firstRunOrdinal"].as_u64() != Some(1)
        || provider["lastRunOrdinal"].as_u64() != Some(1)
        || provider["handoffIds"] != json!([])
        || !matches_fields(
            prompt,
            &[
                ("threadId", thread_id),
                ("runId", run_id),
                ("nodeId", root_id),
                ("role", "user"),
                ("createdBy", "user"),
            ],
        )
        || prompt["streaming"].as_bool() != Some(false)
        || !matches!(source, Some("web" | "mobile"))
        || !field(prompt, "text").is_some_and(|text| {
            !text.trim().is_empty()
                && !text.trim_start().starts_with('/')
                && text.len() <= 64 * 1024
        })
        || ![prompt, user_item]
            .into_iter()
            .all(|row| row["attachments"] == json!([]))
        || ![user_item, preparation].into_iter().all(|row| {
            matches_fields(
                row,
                &[
                    ("threadId", thread_id),
                    ("runId", run_id),
                    ("nodeId", root_id),
                    ("providerThreadId", native_id),
                ],
            ) && nulls(row, &["providerTurnId", "nativeItemRef", "parentItemId"])
        })
        || record_id(user_item) != Some(derived("turn-item:message:", message_id).as_str())
        || record_id(preparation)
            != Some(
                derived(
                    "turn-item:provider:acp:native-item:",
                    &format!("workspace-preparation:{run_id}"),
                )
                .as_str(),
            )
        || !matches_fields(
            user_item,
            &[
                ("type", "user_message"),
                ("status", "completed"),
                ("messageId", message_id),
                ("inputIntent", "turn_start"),
                ("createdBy", "user"),
            ],
        )
        || ![prompt, user_item].into_iter().all(|row| {
            absent(
                row,
                &[
                    "context",
                    "scheduledTaskId",
                    "senderThreadId",
                    "linkedSender",
                    "delegatedCompletion",
                    "notification",
                    "idleCompaction",
                ],
            )
        })
        || field(user_item, "creationSource") != source
        || field(user_item, "text") != field(prompt, "text")
        || !matches_fields(
            preparation,
            &[
                ("type", "command_execution"),
                ("status", "running"),
                ("input", PREPARING),
                ("title", PREPARING),
            ],
        )
        || !nulls(preparation, &["completedAt"])
        || !absent(preparation, &["output", "exitCode", "failure"])
        || !matches!(
            (
                user_item["ordinal"].as_u64(),
                preparation["ordinal"].as_u64()
            ),
            (Some(1_000_001), Some(1_000_002))
        )
        || ![
            (run_row, "requestedAt"),
            (prompt, "createdAt"),
            (user_item, "completedAt"),
            (preparation, "startedAt"),
            (preparation, "updatedAt"),
        ]
        .into_iter()
        .all(|(row, key)| {
            field(row, key)
                .and_then(instant)
                .is_some_and(|at| at <= clock)
        })
    {
        return Err(refused());
    }

    let command = ServerCommand::decode_internal(&json!({
        "type":"prepared-run.release","commandId":release,"threadId":thread,"runId":run,
    }))?;
    let effect = PendingEffect {
        id: EffectId::new(format!("effect:{release}:provider-turn.start:{run}")),
        command_id: release.clone(),
        thread_id: thread.clone(),
        request: EffectRequest::decode(&json!({"type":"provider-turn.start","runId":run}))?,
        available_at: None,
    };
    let checkpoint = json!({
        "id":checkpoint_scope, "threadId":thread, "runId":run, "nodeId":root,
        "parentScopeId":null, "providerThreadId":provider_thread, "kind":"root_run",
        "ordinalWithinParent":0, "advancesAppRunCount":true, "cwd":directory, "createdAt":now,
    });
    let mut next_node = node.clone();
    next_node["checkpointScopeId"] = json!(checkpoint_scope);
    let mut next_preparation = preparation.clone();
    next_preparation["status"] = json!("completed");
    next_preparation["title"] = json!("Workspace ready");
    next_preparation["output"] = json!("Workspace preparation completed.");
    next_preparation["exitCode"] = json!(0);
    next_preparation["completedAt"] = json!(now);
    next_preparation["updatedAt"] = json!(now);
    let mut next_run = run_row.clone();
    next_run["status"] = json!("starting");

    let mut emit = |name, record| {
        let kind = EventKind::parse(name).ok_or_else(refused)?;
        let mut base = EventBase::server(ids.next_event_id(), thread.clone(), now.clone())
            .with_run(run.clone())
            .with_node(root.clone());
        base.provider_instance_id = Some(provider_instance.clone());
        Ok::<_, Invalid>(DomainEvent::new(base, kind, record))
    };
    Ok(RootLaunchReleasePlan {
        command,
        events: [
            emit("checkpoint-scope.created", checkpoint)?,
            emit("node.updated", next_node)?,
            emit("turn-item.updated", next_preparation)?,
            emit("run.updated", next_run)?,
        ],
        effect,
    })
}

fn one<'a>(rows: &'a [Value], id: &str) -> Decoded<&'a Value> {
    match rows {
        [row] if record_id(row) == Some(id) => Ok(row),
        _ => Err(refused()),
    }
}

fn matches_fields(row: &Value, fields: &[(&str, &str)]) -> bool {
    fields
        .iter()
        .all(|(name, value)| field(row, name) == Some(*value))
}

fn nulls(row: &Value, fields: &[&str]) -> bool {
    fields
        .iter()
        .all(|name| row.get(*name) == Some(&Value::Null))
}

fn absent(row: &Value, fields: &[&str]) -> bool {
    fields
        .iter()
        .all(|name| row.get(*name).is_none_or(Value::is_null))
}

fn instant(value: &str) -> Option<jiff::Timestamp> {
    value.ends_with('Z').then(|| value.parse().ok()).flatten()
}

fn entity(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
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
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn derived(prefix: &str, part: &str) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut result = prefix.to_owned();
    for byte in part.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            result.push(char::from(byte));
        } else {
            result.push('%');
            result.push(char::from(HEX[usize::from(byte >> 4)]));
            result.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    result
}

fn refused() -> Invalid {
    Invalid("thread is not the exact private root launch awaiting release".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Pinned ordinal-one fixture, including a reserved but not opened session.
    fn preparing() -> ThreadState {
        let timestamp = "2026-11-01T00:00:00.000Z";
        let item = |id, ordinal| {
            json!({
                "id":id,"threadId":"thread","runId":"run","nodeId":"node",
                "providerThreadId":"provider","providerTurnId":null,"nativeItemRef":null,
                "parentItemId":null,"ordinal":ordinal,"startedAt":timestamp,"updatedAt":timestamp
            })
        };
        let mut prompt_item = item("turn-item:message:message", 1_000_001);
        for (name, value) in json!({
            "type":"user_message","status":"completed","messageId":"message","inputIntent":"turn_start",
            "text":"Start here.","createdBy":"user","creationSource":"web","attachments":[],
            "completedAt":timestamp
        }).as_object().unwrap() {
            prompt_item[name] = value.clone();
        }
        let mut prep_item = item(
            "turn-item:provider:acp:native-item:workspace-preparation%3Arun",
            1_000_002,
        );
        for (name, value) in json!({
            "type":"command_execution","status":"running","title":PREPARING,"input":PREPARING,
            "completedAt":null
        })
        .as_object()
        .unwrap()
        {
            prep_item[name] = value.clone();
        }
        ThreadState {
            thread: Some(json!({
                "id":"thread","projectId":"project","providerInstanceId":"acp-fixture",
                "runtimeMode":"approval-required","interactionMode":"default","activeProviderThreadId":null,
                "archivedAt":null,"deletedAt":null,"worktreePath":null,"branch":null
            })),
            runs: vec![json!({
                "id":"run","threadId":"thread","ordinal":1,"providerInstanceId":"acp-fixture",
                "providerThreadId":"provider","userMessageId":"message","rootNodeId":"node",
                "activeAttemptId":"attempt","status":"preparing","workspacePreparation":{"type":"root"},
                "requestedAt":timestamp,"startedAt":null,"completedAt":null,"checkpointId":null,
                "contextHandoffId":null,"queuePosition":null,
                "modelSelection":{"instanceId":"acp-fixture","model":"fixture"}
            })],
            attempts: vec![json!({
                "id":"attempt","runId":"run","attemptOrdinal":1,"rootNodeId":"node",
                "providerInstanceId":"acp-fixture","providerThreadId":"provider","status":"pending",
                "reason":"initial","providerTurnId":null,"startedAt":null,"completedAt":null
            })],
            nodes: vec![json!({
                "id":"node","threadId":"thread","runId":"run","parentNodeId":null,
                "rootNodeId":"node","kind":"root_turn","status":"pending","countsForRun":true,
                "providerThreadId":"provider","providerTurnId":null,"nativeItemRef":null,
                "runtimeRequestId":null,"checkpointScopeId":null,"startedAt":null,"completedAt":null
            })],
            provider_threads: vec![json!({
                "id":"provider","appThreadId":"thread","driver":"acp","providerInstanceId":"acp-fixture",
                "providerSessionId":"reserved-session","status":"not_loaded","nativeThreadRef":null,
                "ownerNodeId":null,"nativeConversationHeadRef":null,"forkedFrom":null,
                "firstRunOrdinal":1,"lastRunOrdinal":1,"handoffIds":[]
            })],
            messages: vec![json!({
                "id":"message","threadId":"thread","runId":"run","nodeId":"node","role":"user",
                "createdBy":"user","creationSource":"web","text":"Start here.","streaming":false,
                "attachments":[],"createdAt":timestamp
            })],
            turn_items: vec![prompt_item, prep_item],
            updated_at: Timestamp::new(timestamp),
            ..ThreadState::default()
        }
    }

    #[test]
    fn exact_root_release_preserves_preparation_and_refuses_a_changed_or_already_released_run() {
        let directory = std::env::temp_dir();
        let scope = RootLaunchPreparation {
            project: &ProjectId::new("project"),
            thread: &ThreadId::new("thread"),
            launch: &CommandId::new("launch"),
            release: &CommandId::new("release"),
            run: &RunId::new("run"),
            attempt: &RunAttemptId::new("attempt"),
            root: &NodeId::new("node"),
            message: &MessageId::new("message"),
            provider_thread: &ProviderThreadId::new("provider"),
            provider_session: &ProviderSessionId::new("reserved-session"),
            provider_instance: &ProviderInstanceId::new("acp-fixture"),
            checkpoint_scope: &CheckpointScopeId::new("checkpoint"),
            cwd: &directory,
        };
        let now = Timestamp::new("2026-11-01T00:00:01.000Z");
        let mut records = preparing();
        let prepared = plan_root_launch_release(
            &records,
            &scope,
            &now,
            &mut IdAllocator::seeded(["scope-e", "node-e", "item-e", "run-e"]),
        )
        .unwrap();
        assert_eq!(prepared.command.type_tag(), "prepared-run.release");
        assert_eq!(prepared.command.command_id(), scope.release);
        assert_eq!(prepared.events[0].kind.as_str(), "checkpoint-scope.created");
        assert_eq!(
            prepared.events[0].payload["cwd"],
            directory.to_str().unwrap()
        );
        assert_eq!(
            prepared.events[1].payload["checkpointScopeId"],
            "checkpoint"
        );
        assert_eq!(prepared.events[2].payload["status"], "completed");
        assert_eq!(prepared.events[2].payload["title"], "Workspace ready");
        assert_eq!(prepared.events[3].payload["status"], "starting");
        assert_eq!(
            prepared.events[3].payload["workspacePreparation"],
            json!({"type":"root"})
        );
        assert_eq!(
            prepared.effect.id.as_str(),
            "effect:release:provider-turn.start:run"
        );

        records.runs[0] = prepared.events[3].payload.clone();
        assert!(
            plan_root_launch_release(&records, &scope, &now, &mut IdAllocator::random()).is_err()
        );
        records = preparing();
        records.provider_threads[0]["providerSessionId"] = json!("different-session");
        assert!(
            plan_root_launch_release(&records, &scope, &now, &mut IdAllocator::random()).is_err()
        );
    }
}
