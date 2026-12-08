//! Original full projection of a durably admitted first Send before provider
//! delivery. The rows and matching accepted event batch come from one SQLite
//! snapshot. This is not provider acceptance, a live-owner assertion, or a
//! recovery credential. Running/partial and terminal projections are separate.

use rusqlite::params;
use serde_json::{Value, json};

use crate::services::orchestration::{
    db::{Store, Stored},
    events::EventStore,
};

use super::{
    BoundAcpNativeHistoryScope, BoundAcpStart, FirstSendRequest, MAX_SNAPSHOT_BYTES, ScopedReader,
    ServerCommand, conflict, date, exact, id, verify_app_origin,
};
use crate::services::orch_engine::{
    bound_acp_original_history::require_local_root,
    command_replay_sqlite::read_early_thread_replay, first_send::plan_first_send_in_cwd,
    first_send_sqlite::read_exact_bound_send_receipt, ids::IdAllocator,
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
};

#[derive(Debug)]
pub struct BoundAcpStartingProjection {
    /// Acceptance of the initial message/run, not a provider start or ACK.
    pub sequence: u64,
    pub projection: Value,
}

/// Verify the known pre-delivery projection, or fail closed. This deliberately
/// does not answer after production of a native provider turn, a binding, or
/// any subsequent event. It is a read on the existing trusted owner store.
pub fn read_bound_acp_original_starting(
    store: &Store,
    scope: BoundAcpNativeHistoryScope<'_>,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<BoundAcpStartingProjection> {
    let tx = store.connection().unchecked_transaction()?;
    if scope.project != binding.project()
        || scope.thread != binding.thread()
        || scope.thread != request.thread
        || scope.command != command.command_id()
    {
        return Err(conflict());
    }
    require_local_root(&tx, scope.project, scope.thread)?;
    let thread = scope.thread.as_str();
    let ids = request.target;
    let message = request.message;
    let accepted_at = request.accepted_at;
    let dispatch =
        bind_ordinary_text_dispatch(command, scope.thread, message).map_err(|_| conflict())?;
    let expected = plan_first_send_in_cwd(
        &dispatch,
        ids,
        request.provider_template,
        request.model,
        accepted_at,
        &mut IdAllocator::random(),
        binding.cwd(),
    )
    .map_err(|_| conflict())?;
    let model = json!(request.model);

    let sequence = read_exact_bound_send_receipt(store, binding, command, request)?;
    let replay = read_early_thread_replay(store, command)
        .map_err(|_| conflict())?
        .ok_or_else(conflict)?;
    let [
        peer_event,
        run_event,
        attempt_event,
        node_event,
        scope_event,
        prompt_event,
        item_event,
    ] = replay.stored_events.as_slice()
    else {
        return Err(conflict());
    };
    if replay.sequence != sequence
        || item_event.sequence != sequence
        || u64::try_from(EventStore::new(store).latest_agent_sequence(Some(thread))?).ok()
            != Some(sequence)
        || replay
            .stored_events
            .iter()
            .zip(expected.events)
            .any(|(stored, planned)| {
                stored.event.payload != planned.payload
                    || stored.event.kind != planned.kind
                    || stored.command_id.as_ref() != Some(scope.command)
                    || stored.event.base.thread_id != planned.base.thread_id
                    || stored.event.base.occurred_at != planned.base.occurred_at
                    || stored.event.base.run_id != planned.base.run_id
                    || stored.event.base.node_id != planned.base.node_id
                    || stored.event.base.driver != planned.base.driver
                    || stored.event.base.provider_instance_id != planned.base.provider_instance_id
                    || stored.event.base.raw_event_id.is_some()
            })
    {
        return Err(conflict());
    }

    let reader = ScopedReader { tx: &tx, thread };
    let app = reader.one("threads", "thread_id", thread)?;
    if !exact(
        &app,
        &[
            ("id", json!(scope.thread)),
            ("projectId", json!(scope.project)),
            ("providerInstanceId", json!(binding.instance())),
            ("modelSelection", model),
            ("activeProviderThreadId", Value::Null),
            ("forkedFrom", Value::Null),
            ("worktreePath", Value::Null),
            ("archivedAt", Value::Null),
            ("deletedAt", Value::Null),
            ("branch", Value::Null),
            ("runtimeMode", json!("approval-required")),
            ("interactionMode", json!("default")),
            (
                "lineage",
                json!({"parentThreadId":null,"relationshipToParent":null,"rootThreadId":thread}),
            ),
        ],
    ) || !date(&app, "updatedAt")
        || !date(&app, "createdAt")
        || id(&app, "title").is_err()
    {
        return Err(conflict());
    }
    // Reuse the proven generated-birth verifier: as above the stored
    // pre-delivery pointer is null; only the validation copy is adjusted.
    // The result returns the untouched stored record.
    let mut origin = app.clone();
    origin["activeProviderThreadId"] = json!(binding.provider_thread());
    verify_app_origin(&tx, binding, &origin)?;

    let item_id = id(&item_event.event.payload, "id")?;
    let provider_thread = binding.provider_thread().as_str();
    let read_exact = |table, key, row_id, expected: &Value| -> Stored<Value> {
        let row = reader.one(table, key, row_id)?;
        if &row != expected {
            return Err(conflict());
        }
        Ok(row)
    };
    let peer = read_exact(
        "provider_threads",
        "provider_thread_id",
        provider_thread,
        &peer_event.event.payload,
    )?;
    let run = read_exact("runs", "run_id", ids.run.as_str(), &run_event.event.payload)?;
    let attempt = read_exact(
        "run_attempts",
        "attempt_id",
        ids.attempt.as_str(),
        &attempt_event.event.payload,
    )?;
    let node = read_exact(
        "nodes",
        "node_id",
        ids.root.as_str(),
        &node_event.event.payload,
    )?;
    let checkpoint = read_exact(
        "checkpoint_scopes",
        "scope_id",
        ids.checkpoint_scope.as_str(),
        &scope_event.event.payload,
    )?;
    let prompt = read_exact(
        "messages",
        "message_id",
        message.as_str(),
        &prompt_event.event.payload,
    )?;
    let item = read_exact(
        "turn_items",
        "turn_item_id",
        item_id,
        &item_event.event.payload,
    )?;

    reader.require_no_unrepresented_work(
        ids.run.as_str(),
        ids.root.as_str(),
        provider_thread,
        "",
        ids.checkpoint_scope.as_str(),
    )?;
    let extra: bool = tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM orchestration_v2_projection_provider_turns
             WHERE thread_id=?1 OR provider_thread_id=?2 OR run_attempt_id=?3 OR node_id=?4
             UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
             WHERE thread_id=?1 OR provider_session_id=?5
             UNION ALL SELECT 1 FROM orchestration_v2_turn_item_positions
             WHERE thread_id=?1 AND NOT (turn_item_id=?6 AND ordinal=1)
         )",
        params![
            thread,
            provider_thread,
            ids.attempt.as_str(),
            ids.root.as_str(),
            binding.session().as_str(),
            item_id
        ],
        |row| row.get(0),
    )?;
    if extra {
        return Err(conflict());
    }
    // The original full reader includes only provider sessions with a
    // provider_session_bindings row. A verified, unbound ready session is not
    // yet in that array. Provider turns and other work are proved absent.
    let projection = json!({
        "thread": app,
        "runs": [run], "attempts": [attempt], "nodes": [node],
        "subagents": [], "providerSessions": [], "providerThreads": [peer], "providerTurns": [],
        "runtimeRequests": [], "messages": [prompt], "plans": [], "turnItems": [item],
        "checkpointScopes": [checkpoint], "checkpoints": [], "contextHandoffs": [], "contextTransfers": [],
        "visibleTurnItems": [{"position":0,"visibility":"local","sourceThreadId":thread,
            "sourceItemId":item_id,"item":item}],
        "updatedAt": app["updatedAt"],
    });
    if serde_json::to_vec(&projection)
        .map_err(|_| conflict())?
        .len()
        > MAX_SNAPSHOT_BYTES
    {
        return Err(conflict());
    }
    tx.commit()?;
    Ok(BoundAcpStartingProjection {
        sequence,
        projection,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::{
        bound_acp_session_sqlite::register_bound_acp_ready_session,
        first_send::FirstSendIds,
        first_send_sqlite::persist_scoped_bound_acp_first_send,
        ids::{
            CheckpointScopeId, MessageId, NodeId, ProjectId, ProviderInstanceId, ProviderSessionId,
            RunAttemptId, RunId, ThreadId, Timestamp,
        },
    };

    #[test]
    fn original_starting_projection_reads_durable_first_send_without_provider_delivery() {
        const AT: &str = "2026-12-08T14:10:00.000Z";
        const CWD: &str = "/private/synthetic";
        const PROMPT: &str = "The actual accepted pending message";
        let store = Store::open_memory().unwrap();
        let project = ProjectId::new("projection-project");
        let thread = ThreadId::new("projection-thread");
        let instance = ProviderInstanceId::new("projection-instance");
        let session = ProviderSessionId::new("projection-session");
        let model = json!({"instanceId":instance,"model":"test-model"});
        let app = json!({
            "id":thread,"projectId":project,"providerInstanceId":instance,"title":"Starting thread",
            "modelSelection":model,"runtimeMode":"approval-required","interactionMode":"default",
            "branch":null,"worktreePath":null,"activeProviderThreadId":null,
            "createdAt":AT,"updatedAt":AT,"archivedAt":null,"deletedAt":null,"forkedFrom":null,
            "createdBy":"system","creationSource":"server","historyOrigin":"native",
            "lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":thread}
        });
        let conn = store.connection();
        conn.execute(
            "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
             VALUES (?1,'Starting project',?2,'[]',?3,?3)",
            params![project.as_str(), CWD, AT],
        ).unwrap();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads
             (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
              created_at,updated_at,payload_json,provider_instance_id)
             VALUES (?1,?2,'Starting thread',?3,'approval-required','default',?4,?4,?5,?3)",
            params![
                thread.as_str(),
                project.as_str(),
                instance.as_str(),
                AT,
                app.to_string()
            ],
        )
        .unwrap();
        let binding = BoundAcpStart::capture(
            &project,
            &thread,
            &session,
            &instance,
            std::path::Path::new(CWD),
            &json!({"id":session,"driver":"acp","providerInstanceId":instance,
                "status":"ready","model":null,"cwd":CWD,"createdAt":AT,"updatedAt":AT,
                "capabilities":{},"extensionStatuses":[],"lastError":null}),
            &json!({"id":"projection-peer","driver":"acp","providerInstanceId":instance,
                "providerSessionId":session,"appThreadId":thread,"ownerNodeId":null,
                "nativeThreadRef":{"driver":"acp","nativeId":"synthetic-only","strength":"strong"},
                "nativeConversationHeadRef":null,"status":"idle","firstRunOrdinal":null,
                "lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,
                "pendingBackgroundTasks":[],"contextUsage":null,"createdAt":AT,"updatedAt":AT}),
        )
        .unwrap();
        register_bound_acp_ready_session(&store, &binding).unwrap();
        let command = ServerCommand::decode_client(&json!({
            "type":"message.dispatch","commandId":"starting-proof-command","threadId":thread,
            "messageId":"starting-message","createdBy":"user","creationSource":"web",
            "text":PROMPT,"attachments":[],"dispatchMode":{"type":"start_immediately"}
        }))
        .unwrap();
        let message = MessageId::new("starting-message");
        let run = RunId::new("starting-run");
        let attempt = RunAttemptId::new("starting-attempt");
        let node = NodeId::new("starting-node");
        let checkpoint_scope = CheckpointScopeId::new("starting-checkpoint");
        let now = Timestamp::new("2026-12-08T14:10:00.001Z");
        let request = || FirstSendRequest {
            thread: &thread,
            message: &message,
            target: FirstSendIds {
                run: &run,
                attempt: &attempt,
                root: &node,
                checkpoint_scope: &checkpoint_scope,
                provider_thread: binding.provider_thread(),
                instance: &instance,
            },
            provider_template: binding.idle(),
            model: model.as_object().unwrap(),
            accepted_at: &now,
        };
        let read = || {
            read_bound_acp_original_starting(
                &store,
                BoundAcpNativeHistoryScope {
                    project: &project,
                    thread: &thread,
                    command: command.command_id(),
                },
                &binding,
                &command,
                request(),
            )
        };
        assert!(read().is_err());
        let saved = persist_scoped_bound_acp_first_send(
            &store,
            &project,
            &binding,
            &command,
            request(),
            &mut IdAllocator::random(),
        )
        .unwrap();
        let result = read().unwrap();
        assert_eq!(result.sequence, saved.result.sequence);
        assert_eq!(result.projection["thread"], app);
        assert_eq!(result.projection["runs"][0]["status"], "starting");
        assert_eq!(result.projection["attempts"][0]["status"], "pending");
        assert_eq!(result.projection["messages"][0]["text"], PROMPT);
        assert_eq!(
            result.projection["visibleTurnItems"][0]["item"]["text"],
            PROMPT
        );
        assert_eq!(result.projection["providerSessions"], json!([]));
        assert_eq!(result.projection["providerTurns"], json!([]));
        conn.execute(
            "UPDATE orchestration_v2_projection_messages
             SET payload_json=json_set(payload_json,'$.text','forged') WHERE message_id=?1",
            [message.as_str()],
        )
        .unwrap();
        assert!(read().is_err());
    }
}
