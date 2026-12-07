//! Insert-only staging of one already-bound ACP ready record. The caller
//! supplies a disposable store it owns; this does not open a process, create
//! a project/thread, attach a binding, or mark any provider thread active.

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;

use super::{
    bound_acp_selected_enrollment::SelectedEnrollmentProof, bound_acp_start::BoundAcpStart,
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

const MAX_ROW_BYTES: i64 = 128 * 1024;

/// Register an exact captured ready record for this pristine project thread.
/// Returns `false` only for an identical previously inserted row while the
/// same pristine scope still holds. Binding/dispatch is a separate fence.
pub fn register_bound_acp_ready_session(store: &Store, start: &BoundAcpStart) -> Stored<bool> {
    register_bound_acp_ready_session_with_enrollment(store, start, None)
}

pub(super) fn register_bound_acp_ready_session_with_enrollment(
    store: &Store,
    start: &BoundAcpStart,
    enrollment: Option<&SelectedEnrollmentProof>,
) -> Stored<bool> {
    let thread = start.thread().as_str();
    let project = start.project().as_str();
    let session = start.session().as_str();
    let instance = start.instance().as_str();
    let ready = start.ready();
    let updated = ready["updatedAt"].as_str().ok_or_else(conflict)?;
    let model = ready.get("model").and_then(Value::as_str);
    let payload = serde_json::to_string(ready).map_err(|_| conflict())?;
    if payload.len() > MAX_ROW_BYTES as usize {
        return Err(conflict());
    }

    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    if let Some(enrollment) = enrollment {
        enrollment.verify(&tx, start, None)?;
    }
    let app: String = tx
        .query_row(
            "SELECT thread.payload_json
             FROM orchestration_v2_projection_threads AS thread
             JOIN projection_projects AS project ON project.project_id=thread.project_id
             WHERE thread.thread_id=?1 AND thread.project_id=?2 AND thread.provider_instance_id=?3
               AND thread.active_provider_thread_id IS NULL
               AND thread.archived_at IS NULL AND thread.deleted_at IS NULL
               AND project.archived_at IS NULL AND project.deleted_at IS NULL
               AND typeof(thread.payload_json)='text' AND octet_length(thread.payload_json)<=?4",
            params![thread, project, instance, MAX_ROW_BYTES],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(conflict)?;
    let app: Value = serde_json::from_str(&app).map_err(|_| conflict())?;
    if app["id"].as_str() != Some(thread)
        || app["projectId"].as_str() != Some(project)
        || app["providerInstanceId"].as_str() != Some(instance)
        || ["activeProviderThreadId", "archivedAt", "deletedAt"]
            .into_iter()
            .any(|key| app.get(key) != Some(&Value::Null))
    {
        return Err(conflict());
    }

    let busy: bool = tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM orchestration_v2_projection_provider_sessions
               WHERE thread_id=?1 AND provider_session_id<>?2
             UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_session_bindings
               WHERE thread_id=?1 OR provider_session_id=?2
             UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads
               WHERE thread_id=?1 OR provider_session_id=?2 OR provider_thread_id=?3
             UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns
               WHERE thread_id=?1 OR provider_thread_id=?3
             UNION ALL SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
             UNION ALL SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1
             UNION ALL SELECT 1 FROM orchestration_v2_projection_nodes WHERE thread_id=?1
             UNION ALL SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1
             UNION ALL SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
             UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1
             UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
             UNION ALL SELECT 1 FROM provider_session_runtime WHERE thread_id=?1
             UNION ALL SELECT 1 FROM orchestration_command_receipts
               WHERE aggregate_kind='thread' AND aggregate_id=?1
                 AND command_type<>'thread.create'
             UNION ALL SELECT 1 FROM orchestration_v2_command_receipts
               WHERE thread_id=?1 AND command_type<>'thread.create'
         )",
        params![thread, session, start.provider_thread().as_str()],
        |row| row.get(0),
    )?;
    if busy {
        return Err(conflict());
    }

    // A session ID occupied elsewhere must not be overwritten, including
    // rows whose indexed fields, status or recorded provenance contradict
    // the captured handshake.
    let occupied: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_sessions
         WHERE provider_session_id=?1)",
        [session],
        |row| row.get(0),
    )?;
    if occupied {
        let prior: String = tx
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_provider_sessions
                 WHERE provider_session_id=?1 AND thread_id=?2 AND provider=?3
                   AND provider_instance_id=?3 AND driver='acp' AND status='ready'
                   AND updated_at=?4 AND model IS ?5
                   AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
                params![session, thread, instance, updated, model, MAX_ROW_BYTES],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(conflict)?;
        if &serde_json::from_str::<Value>(&prior).map_err(|_| conflict())? != ready {
            return Err(conflict());
        }
        tx.commit()?;
        return Ok(false);
    }
    if tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_sessions
             (provider_session_id,thread_id,provider,status,model,updated_at,payload_json,
              driver,provider_instance_id)
         VALUES (?1,?2,?3,'ready',?4,?5,?6,'acp',?3)",
        params![session, thread, instance, model, updated, payload],
    )? != 1
    {
        return Err(conflict());
    }
    tx.commit()?;
    Ok(true)
}

fn conflict() -> StoreError {
    StoreError("bound ACP ready-session registration conflict".into())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::services::orch_engine::ids::{
        ProjectId, ProviderInstanceId, ProviderSessionId, ThreadId,
    };

    const TIME: &str = "2026-12-07T20:00:00.000Z";
    const PROJECT: &str = "fixture-project";
    const THREAD: &str = "fixture-thread";
    const INSTANCE: &str = "fixture-provider";

    fn start(project: &str, thread: &str, session: &str, native: &str) -> BoundAcpStart {
        BoundAcpStart::capture(
            &ProjectId::new(project),
            &ThreadId::new(thread),
            &ProviderSessionId::new(session),
            &ProviderInstanceId::new(INSTANCE),
            Path::new("/private/synthetic"),
            &json!({
                "id":session,"driver":"acp","providerInstanceId":INSTANCE,"status":"ready",
                "cwd":"/private/synthetic","model":null,"capabilities":{},
                "extensionStatuses":[],"createdAt":TIME,"updatedAt":TIME,"lastError":null
            }),
            &json!({
                "id":format!("wire-acp:{session}"),"driver":"acp","providerInstanceId":INSTANCE,
                "providerSessionId":session,"appThreadId":thread,"ownerNodeId":null,
                "nativeThreadRef":{"driver":"acp","nativeId":native,"strength":"strong"},
                "nativeConversationHeadRef":null,"status":"idle","firstRunOrdinal":null,
                "lastRunOrdinal":null,"handoffIds":[],"forkedFrom":null,
                "pendingBackgroundTasks":[],"contextUsage":null,"createdAt":TIME,"updatedAt":TIME
            }),
        )
        .unwrap()
    }

    fn storage() -> Store {
        let store = Store::open_memory().unwrap();
        let db = store.connection();
        db.execute(
            "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
             VALUES (?1,'Generated project','/private/synthetic','[]',?2,?2)",
            params![PROJECT,TIME],
        ).unwrap();
        for thread in [THREAD, "fixture-neighbor"] {
            db.execute(
                "INSERT INTO orchestration_v2_projection_threads
                     (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                      created_at,updated_at,payload_json,provider_instance_id)
                 VALUES (?1,?2,'Generated thread',?3,'approval-required','default',?4,?4,?5,?3)",
                params![
                    thread,
                    PROJECT,
                    INSTANCE,
                    TIME,
                    json!({
                        "id":thread,"projectId":PROJECT,"providerInstanceId":INSTANCE,
                        "activeProviderThreadId":null,"archivedAt":null,"deletedAt":null
                    })
                    .to_string()
                ],
            )
            .unwrap();
        }
        store
    }

    #[test]
    fn only_the_selected_pristine_thread_can_stage_and_replay_its_exact_ready_row() {
        let store = storage();
        let db = store.connection();
        let exact = start(PROJECT, THREAD, "fixture-session", "provider-chosen-id");
        let wrong_project = start(
            "other-project",
            THREAD,
            "fixture-session",
            "provider-chosen-id",
        );
        assert!(register_bound_acp_ready_session(&store, &wrong_project).is_err());
        assert!(register_bound_acp_ready_session(&store, &exact).unwrap());
        assert!(!register_bound_acp_ready_session(&store, &exact).unwrap());
        for rejected in [
            start(
                PROJECT,
                "fixture-neighbor",
                "fixture-session",
                "provider-chosen-id",
            ),
            start(PROJECT, THREAD, "different-session", "different-native-id"),
        ] {
            assert!(register_bound_acp_ready_session(&store, &rejected).is_err());
        }
        let exclusions: (String, i64, i64, i64, i64) = db.query_row(
            "SELECT payload_json,
                 (SELECT count(*) FROM orchestration_v2_projection_provider_sessions),
                 (SELECT count(*) FROM orchestration_v2_projection_provider_session_bindings),
                 (SELECT count(*) FROM orchestration_v2_projection_provider_threads),
                 (SELECT count(*) FROM orchestration_v2_projection_threads
                   WHERE active_provider_thread_id IS NOT NULL)
             FROM orchestration_v2_projection_provider_sessions WHERE provider_session_id='fixture-session'",
            [],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
        ).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&exclusions.0).unwrap(),
            *exact.ready()
        );
        assert_eq!(
            (exclusions.1, exclusions.2, exclusions.3, exclusions.4),
            (1, 0, 0, 0)
        );

        db.execute(
            "UPDATE projection_projects SET archived_at=?1 WHERE project_id=?2",
            params![TIME, PROJECT],
        )
        .unwrap();
        assert!(register_bound_acp_ready_session(&store, &exact).is_err());
    }
}
