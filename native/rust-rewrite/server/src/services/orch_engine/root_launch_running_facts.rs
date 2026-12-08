//! Pure Starting-to-Running planner for the first run of an isolated release.
//!
//! Register this as a private child of root_launch_release_sqlite. An actual
//! writer must authenticate both receipts, the current generation-one claim,
//! observed peer identity and the complete current projection in its own
//! transaction. A plan alone is not authorization to persist or prompt.

use super::*;
use crate::services::orch_engine::{
    bound_acp_start::BoundAcpStart,
    event::{DomainEvent, EventBase, EventKind},
    state::field,
};

pub(in crate::services::orch_engine) struct RootLaunchRunningFacts {
    pub start: [DomainEvent; 5],
    pub attachment: DomainEvent,
}

pub(super) fn exact_released_projection(
    sealed: &ReleasedRootLaunch,
    released_at: &Timestamp,
) -> Stored<ThreadState> {
    let seed = &sealed.seed.0;
    if sealed.sequence <= seed.sequence
        || sealed.command.as_str() != format!("{}:release", seed.command)
    {
        return Err(refused());
    }
    let preparing = &seed.preparing;
    let mut expected = ThreadState {
        thread: Some(preparing["thread"].clone()),
        runs: records(preparing, "runs")?,
        attempts: records(preparing, "attempts")?,
        nodes: records(preparing, "nodes")?,
        provider_threads: records(preparing, "providerThreads")?,
        messages: records(preparing, "messages")?,
        turn_items: records(preparing, "turnItems")?,
        updated_at: Timestamp::new(field(preparing, "updatedAt").ok_or_else(refused)?),
        ..Default::default()
    };
    let [node] = expected.nodes.as_slice() else {
        return Err(refused());
    };
    let [attempt] = expected.attempts.as_slice() else {
        return Err(refused());
    };
    let root = NodeId::new(id(node)?);
    let attempt = RunAttemptId::new(id(attempt)?);
    let checkpoint = CheckpointScopeId::new(format!(
        "checkpoint-scope:thread:{}:name:root",
        super::super::super::part(seed.thread.as_str())
    ));
    let plan = plan_root_launch_release(
        &expected,
        &RootLaunchPreparation {
            project: &seed.project,
            thread: &seed.thread,
            launch: &seed.command,
            release: &sealed.command,
            run: &seed.run,
            attempt: &attempt,
            root: &root,
            message: &seed.message,
            provider_thread: &seed.provider_thread,
            provider_session: &seed.provider_session,
            provider_instance: &seed.instance,
            checkpoint_scope: &checkpoint,
            cwd: &seed.cwd,
        },
        released_at,
        &mut IdAllocator::random(),
    )
    .map_err(|_| refused())?;
    let [checkpoint, node, preparation, run] = plan.events.map(|event| event.payload);
    expected.checkpoint_scopes = vec![checkpoint];
    expected.nodes = vec![node];
    expected.runs = vec![run];
    expected.turn_items[1] = preparation;
    expected.updated_at = released_at.clone();
    Ok(expected)
}

pub(in crate::services::orch_engine) fn plan_root_launch_running_facts(
    sealed: &ReleasedRootLaunch,
    snapshot: &ThreadState,
    bound: &BoundAcpStart,
    confirmed_model: &str,
    released_at: &Timestamp,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<RootLaunchRunningFacts> {
    // This snapshot is the release projection before ready/session records
    // have been registered. The eventual write registers the same bound
    // ready record before invoking the existing-row Start projector.
    if snapshot != &exact_released_projection(sealed, released_at)? {
        return Err(refused());
    }
    let seed = &sealed.seed.0;
    let ready = bound.ready();
    let idle = bound.idle();
    let released = utc(released_at.as_str())?;
    let now = utc(started_at.as_str())?;
    let run = &snapshot.runs[0];
    let model = field(&run["modelSelection"], "model").ok_or_else(refused)?;
    let root = NodeId::new(id(&snapshot.nodes[0])?);
    let app = snapshot.thread.as_ref().ok_or_else(refused)?;
    let mode = field(app, "runtimeMode").ok_or_else(refused)?;
    let interaction = field(app, "interactionMode").ok_or_else(refused)?;
    if released > now
        || &seed.project != bound.project()
        || &seed.thread != bound.thread()
        || &seed.provider_session != bound.session()
        || &seed.provider_thread != bound.provider_thread()
        || &seed.instance != bound.instance()
        || seed.cwd.to_str() != Some(bound.cwd())
        || model != confirmed_model
        || ready
            .get("model")
            .is_some_and(|value| !value.is_null() && value.as_str() != Some(model))
        || [ready, idle].into_iter().any(|record| {
            ["createdAt", "updatedAt"].into_iter().any(|name| {
                field(record, name)
                    .and_then(|at| utc(at).ok())
                    .is_none_or(|at| at > now)
            })
        })
    {
        return Err(refused());
    }

    // Preserve the preallocated row's exact optional-field representation.
    // In particular the wire actor may report empty pendingBackgroundTasks
    // even though the original not-loaded reservation omitted that field.
    let mut running_thread = snapshot.provider_threads[0].clone();
    running_thread["nativeThreadRef"] = idle["nativeThreadRef"].clone();
    running_thread["status"] = json!("active");
    running_thread["firstRunOrdinal"] = json!(1);
    running_thread["lastRunOrdinal"] = json!(1);
    running_thread["contextUsage"] = Value::Null;
    running_thread["createdAt"] = snapshot.provider_threads[0]["createdAt"].clone();
    running_thread["updatedAt"] = json!(started_at);

    let mut running_run = run.clone();
    running_run["status"] = json!("running");
    running_run["startedAt"] = json!(started_at);

    let mut running_attempt = snapshot.attempts[0].clone();
    running_attempt["status"] = json!("running");
    running_attempt["nativeThreadId"] = json!(bound.native_session());
    running_attempt["startedAt"] = json!(started_at);
    running_attempt["startedModes"] = json!({"runtimeMode":mode,"interactionMode":interaction});

    let mut running_node = snapshot.nodes[0].clone();
    running_node["status"] = json!("running");
    running_node["startedAt"] = json!(started_at);

    let mut emit = |name, payload, provider| {
        let mut base =
            EventBase::server(ids.next_event_id(), seed.thread.clone(), started_at.clone());
        if provider {
            base = base.with_provider("acp", seed.instance.clone());
        } else {
            base = base.with_run(seed.run.clone()).with_node(root.clone());
            base.provider_instance_id = Some(seed.instance.clone());
        }
        Ok::<_, StoreError>(DomainEvent::new(
            base,
            EventKind::parse(name).ok_or_else(refused)?,
            payload,
        ))
    };
    Ok(RootLaunchRunningFacts {
        start: [
            emit("provider-session.updated", ready.clone(), true)?,
            emit("provider-thread.updated", running_thread, true)?,
            emit("run.updated", running_run, false)?,
            emit("run-attempt.updated", running_attempt, false)?,
            emit("node.updated", running_node, false)?,
        ],
        attachment: emit("provider-session.attached", ready.clone(), true)?,
    })
}

fn utc(text: &str) -> Stored<jiff::Timestamp> {
    if !text.ends_with('Z') {
        return Err(refused());
    }
    text.parse().map_err(|_| refused())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_launch_running_facts_preserve_workspace_and_reject_drift() {
        let owner = DormantShellOwner::new().unwrap();
        let thread = ThreadId::new(Uuid::new_v4().to_string());
        let command = CommandId::new(Uuid::new_v4().to_string());
        let message = MessageId::new(Uuid::new_v4().to_string());
        let model = owner.model().to_owned();
        let create = ServerCommand::decode_client(&json!({
            "type":"thread.create","commandId":command,"threadId":thread,
            "projectId":owner.project_id(),"title":"Scoped root startup","createdBy":"user",
            "creationSource":"web","runtimeMode":"approval-required","interactionMode":"default",
            "branch":null,"worktreePath":null,
            "modelSelection":{"instanceId":owner.provider_instance(),"model":model}
        }))
        .unwrap();
        let text = "One bound first message";
        let admitted = owner
            .admit_private_root_launch(&thread, &command, &create, &message, text)
            .unwrap();
        let released = owner
            .into_preparing_root_launch_seed(&create, &message, text, admitted.sequence)
            .unwrap()
            .release_private_root()
            .unwrap();
        let seed = &released.seed.0;
        let conn = seed.store.connection();
        let receipt = ReceiptStore::on_connection(conn)
            .get(released.command.as_str())
            .unwrap()
            .unwrap();
        let released_at = Timestamp::new(receipt.accepted_at);
        let actual = |sql| {
            let raw: String = conn.query_row(sql, [], |r| r.get(0)).unwrap();
            serde_json::from_str::<Value>(&raw).unwrap()
        };
        let preparing = &seed.preparing;
        let snapshot = ThreadState {
            thread: Some(actual(
                "SELECT payload_json FROM orchestration_v2_projection_threads",
            )),
            provider_threads: records(preparing, "providerThreads").unwrap(),
            runs: vec![actual(
                "SELECT payload_json FROM orchestration_v2_projection_runs",
            )],
            attempts: records(preparing, "attempts").unwrap(),
            nodes: vec![actual(
                "SELECT payload_json FROM orchestration_v2_projection_nodes",
            )],
            messages: records(preparing, "messages").unwrap(),
            turn_items: vec![
                actual(
                    "SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE ordinal=1000001",
                ),
                actual(
                    "SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE ordinal=1000002",
                ),
            ],
            checkpoint_scopes: vec![actual(
                "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes",
            )],
            updated_at: released_at.clone(),
            ..Default::default()
        };
        let started_at = Timestamp::now();
        let ready = json!({
            "id":seed.provider_session,"driver":"acp","providerInstanceId":seed.instance,
            "status":"ready","cwd":seed.cwd,"model":model,"capabilities":{},
            "createdAt":started_at,"updatedAt":started_at,"lastError":null
        });
        let idle = json!({
            "id":seed.provider_thread,"driver":"acp","providerInstanceId":seed.instance,
            "providerSessionId":seed.provider_session,"appThreadId":seed.thread,"ownerNodeId":null,
            "nativeThreadRef":{"driver":"acp","nativeId":"synthetic-session","strength":"strong"},
            "status":"idle","nativeConversationHeadRef":null,"firstRunOrdinal":null,
            "lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,"contextUsage":null,
            "createdAt":started_at,"updatedAt":started_at
        });
        let bind = |idle| {
            BoundAcpStart::capture(
                &seed.project,
                &seed.thread,
                &seed.provider_session,
                &seed.instance,
                &seed.cwd,
                &ready,
                idle,
            )
            .unwrap()
        };
        let bound = bind(&idle);
        let plan = |snapshot, bound, model| {
            plan_root_launch_running_facts(
                &released,
                snapshot,
                bound,
                model,
                &released_at,
                &started_at,
                &mut IdAllocator::random(),
            )
        };
        let result = plan(&snapshot, &bound, &model).unwrap();
        assert_eq!(
            result.start.each_ref().map(|e| e.kind.as_str()),
            [
                "provider-session.updated",
                "provider-thread.updated",
                "run.updated",
                "run-attempt.updated",
                "node.updated",
            ]
        );
        assert_eq!(result.attachment.kind.as_str(), "provider-session.attached");
        assert_eq!(result.attachment.payload, result.start[0].payload);
        assert_eq!(result.start[1].payload["id"], seed.provider_thread.as_str());
        assert_eq!(
            result.start[2].payload["workspacePreparation"],
            json!({"type":"root"})
        );
        assert_eq!(
            result.start[3].payload["nativeThreadId"],
            "synthetic-session"
        );
        assert_eq!(
            result.start[4].payload["checkpointScopeId"],
            snapshot.nodes[0]["checkpointScopeId"]
        );
        let mut changed = snapshot.clone();
        changed.turn_items[1]["ordinal"] = json!(2);
        assert!(plan(&changed, &bound, &model).is_err());
        assert!(plan(&snapshot, &bound, "different-model").is_err());
        let mut wrong_idle = idle.clone();
        wrong_idle["id"] = json!("wire-acp:wrong-thread");
        assert!(plan(&snapshot, &bind(&wrong_idle), &model).is_err());
        assert_eq!(snapshot.turn_items[1]["status"], "completed");
    }
}
