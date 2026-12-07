//! Generated fixture setup. Nothing here opens a provider or reads a project.

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Map, Value, json};
use uuid::{Uuid, Variant, Version};

use super::{PREVIEW_INSTANCE, PreviewError, PreviewSend, identity::session_id};
use crate::services::{orch_engine::ids::Timestamp, orchestration::db::Store};

const TITLE: &str = "Generated preview thread";
const CWD: &str = "/fixture-not-executed";
const MAX_PROJECTION_BYTES: usize = 32 * 1024;

pub(super) fn seed(store: &Store, send: &PreviewSend, now: &Timestamp) -> Result<(), PreviewError> {
    let thread = send.thread.as_str();
    let project = send.project.to_string();
    let session = send.provider_session.as_str();
    let now_text = now.as_str();
    if now_text.parse::<jiff::Timestamp>().is_err() {
        return Err(PreviewError::Invalid);
    }
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)
        .map_err(|_| PreviewError::State)?;
    if !registered(&tx, thread, &project, session)? {
        let app = json!({
            "id":thread,"projectId":project,"title":TITLE,"activeProviderThreadId":null,
            "providerInstanceId":PREVIEW_INSTANCE,"archivedAt":null,"deletedAt":null,
            "worktreePath":null,"forkedFrom":null,"runtimeMode":"approval-required",
            "interactionMode":"default","createdAt":now_text,"updatedAt":now_text
        });
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads
                 (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                  created_at, updated_at, payload_json, provider_instance_id)
                 VALUES (?1, ?2, ?3, ?4, 'approval-required', 'default', ?5, ?5, ?6, ?4)",
            params![
                thread,
                project,
                TITLE,
                PREVIEW_INSTANCE,
                now_text,
                app.to_string()
            ],
        )
        .map_err(|_| PreviewError::State)?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_provider_sessions
                 (provider_session_id, thread_id, provider, provider_instance_id,
                  driver, status, updated_at, payload_json)
                 VALUES (?1, ?2, ?3, ?3, 'acp', 'ready', ?4, ?5)",
            params![
                session,
                thread,
                PREVIEW_INSTANCE,
                now_text,
                ready_session(session, now).to_string()
            ],
        )
        .map_err(|_| PreviewError::State)?;
    }
    tx.commit().map_err(|_| PreviewError::State)
}

pub(super) fn require_registered(store: &Store, send: &PreviewSend) -> Result<(), PreviewError> {
    require_scoped(
        store,
        send.thread.as_str(),
        &send.project.to_string(),
        send.provider_session.as_str(),
    )
}

pub(super) fn require_scope(
    store: &Store,
    project: Uuid,
    thread: Uuid,
) -> Result<(), PreviewError> {
    if ![project, thread]
        .into_iter()
        .all(|id| id.get_variant() == Variant::RFC4122 && id.get_version() == Some(Version::Random))
    {
        return Err(PreviewError::Invalid);
    }
    require_scoped(
        store,
        &thread.to_string(),
        &project.to_string(),
        session_id(thread).as_str(),
    )
}

fn require_scoped(
    store: &Store,
    thread: &str,
    project: &str,
    session: &str,
) -> Result<(), PreviewError> {
    let connection = store.connection();
    if !connection.is_autocommit() {
        return if registered(connection, thread, project, session)? {
            Ok(())
        } else {
            Err(PreviewError::State)
        };
    }
    let tx = connection
        .unchecked_transaction()
        .map_err(|_| PreviewError::State)?;
    if !registered(&tx, thread, project, session)? {
        return Err(PreviewError::State);
    }
    tx.commit().map_err(|_| PreviewError::State)
}

fn registered(
    tx: &Connection,
    thread: &str,
    project: &str,
    session: &str,
) -> Result<bool, PreviewError> {
    let app_exists = tx
        .query_row(
            "SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?1",
            [thread],
            |_| Ok(()),
        )
        .optional()
        .map_err(|_| PreviewError::State)?
        .is_some();
    let mut sessions = tx
        .prepare(
            "SELECT provider_session_id, thread_id, status, driver, provider, provider_instance_id,
                updated_at, model,
                CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?3
                     THEN payload_json END
         FROM orchestration_v2_projection_provider_sessions
         WHERE provider_session_id=?1 OR thread_id=?2 LIMIT 2",
        )
        .map_err(|_| PreviewError::State)?;
    let mut rows = sessions
        .query(params![session, thread, MAX_PROJECTION_BYTES])
        .map_err(|_| PreviewError::State)?;
    let session_exists = if let Some(row) = rows.next().map_err(|_| PreviewError::State)? {
        let updated: String = row.get(6).map_err(|_| PreviewError::State)?;
        let payload: String = row.get(8).map_err(|_| PreviewError::State)?;
        let payload: Value = serde_json::from_str(&payload).map_err(|_| PreviewError::State)?;
        if row.get::<_, String>(0).map_err(|_| PreviewError::State)? != session
            || row.get::<_, String>(1).map_err(|_| PreviewError::State)? != thread
            || row.get::<_, String>(2).map_err(|_| PreviewError::State)? != "ready"
            || row.get::<_, String>(3).map_err(|_| PreviewError::State)? != "acp"
            || row.get::<_, String>(4).map_err(|_| PreviewError::State)? != PREVIEW_INSTANCE
            || row.get::<_, String>(5).map_err(|_| PreviewError::State)? != PREVIEW_INSTANCE
            || row
                .get::<_, Option<String>>(7)
                .map_err(|_| PreviewError::State)?
                .is_some()
            || updated.parse::<jiff::Timestamp>().is_err()
        {
            return Err(PreviewError::State);
        }
        let created = payload["createdAt"]
            .as_str()
            .filter(|value| value.parse::<jiff::Timestamp>().is_ok())
            .ok_or(PreviewError::State)?;
        let mut expected = ready_session(session, &Timestamp::new(created));
        expected["updatedAt"] = json!(updated);
        if payload != expected || rows.next().map_err(|_| PreviewError::State)?.is_some() {
            return Err(PreviewError::State);
        }
        true
    } else {
        false
    };
    drop(rows);
    drop(sessions);

    match (app_exists, session_exists) {
        (false, false) => Ok(false),
        (true, true) => {
            let (active, created, updated, app): (Option<String>, String, String, String) = tx
                .query_row(
                    "SELECT active_provider_thread_id, created_at, updated_at, payload_json
                     FROM orchestration_v2_projection_threads
                     WHERE thread_id=?1 AND project_id=?2 AND title=?3
                        AND default_provider=?4 AND provider_instance_id=?4
                        AND runtime_mode='approval-required' AND interaction_mode='default'
                        AND archived_at IS NULL AND deleted_at IS NULL AND fork_run_ids_json IS NULL
                        AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
                    params![
                        thread,
                        project,
                        TITLE,
                        PREVIEW_INSTANCE,
                        MAX_PROJECTION_BYTES
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .map_err(|_| PreviewError::State)?;
            let app: Value = serde_json::from_str(&app).map_err(|_| PreviewError::State)?;
            let same = [
                ("id", thread),
                ("projectId", project),
                ("title", TITLE),
                ("providerInstanceId", PREVIEW_INSTANCE),
                ("runtimeMode", "approval-required"),
                ("interactionMode", "default"),
                ("createdAt", created.as_str()),
                ("updatedAt", updated.as_str()),
            ];
            if !same
                .iter()
                .all(|(key, value)| app[*key].as_str() == Some(*value))
                || app.get("activeProviderThreadId") != Some(&json!(active))
                || !["archivedAt", "deletedAt", "worktreePath", "forkedFrom"]
                    .iter()
                    .all(|key| app.get(*key) == Some(&Value::Null))
                || created.parse::<jiff::Timestamp>().is_err()
                || updated.parse::<jiff::Timestamp>().is_err()
            {
                return Err(PreviewError::State);
            }
            if let Some(active) = active {
                tx.query_row(
                    "SELECT 1 FROM orchestration_v2_projection_provider_threads
                     WHERE provider_thread_id=?1 AND thread_id=?2 AND provider_session_id=?3
                       AND provider_instance_id=?4",
                    params![active, thread, session, PREVIEW_INSTANCE],
                    |_| Ok(()),
                )
                .map_err(|_| PreviewError::State)?;
            }
            Ok(true)
        }
        _ => Err(PreviewError::State),
    }
}

fn ready_session(session: &str, now: &Timestamp) -> Value {
    json!({
        "id":session,"driver":"acp","providerInstanceId":PREVIEW_INSTANCE,
        "status":"ready","cwd":CWD,"model":null,"capabilities":capabilities(),
        "extensionStatuses":[],"createdAt":now.as_str(),"updatedAt":now.as_str(),"lastError":null
    })
}

fn flags(names: &[&str]) -> Value {
    Value::Object(Map::from_iter(
        names.iter().map(|key| ((*key).into(), json!(false))),
    ))
}

fn capabilities() -> Value {
    let mut turns = flags(&[
        "exposesNativeTurnId",
        "emitsTurnStarted",
        "emitsTurnCompleted",
        "supportsInterrupt",
        "supportsActiveSteering",
        "supportsSteeringByInterruptRestart",
        "supportsQueuedMessages",
    ]);
    turns["terminalStatusQuality"] = json!("strong");
    turns["supportsInterrupt"] = json!(true);
    let mut context = flags(&[
        "acceptsSystemContext",
        "acceptsDeveloperContext",
        "acceptsSyntheticUserContext",
        "canGenerateSummaries",
        "canConsumeHandoffSummaries",
        "supportsDeltaHandoff",
        "supportsFullThreadHandoff",
    ]);
    context["maxRecommendedHandoffChars"] = Value::Null;
    json!({
        "sessions":flags(&["supportsMultipleProviderThreadsPerSession","supportsModelSwitchInSession",
            "supportsProviderSwitchingViaHandoff","supportsRuntimeModeSwitchInSession","pendingRequestsSurviveRestart"]),
        "threads":flags(&["canCreateEmptyThread","canReadThreadSnapshot","canRollbackThread","canForkThread",
            "canForkFromTurn","canForkFromSubagentThread","exposesNativeThreadId"]),
        "turns":turns,
        "streaming":flags(&["streamsAssistantText","streamsReasoning","streamsToolOutput","streamsPlanText","emitsMessageCompleted"]),
        "tools":flags(&["exposesToolItemIds","emitsToolStarted","emitsToolCompleted","emitsToolOutput",
            "supportsMcpTools","supportsDynamicToolCallbacks"]),
        "approvals":flags(&["supportsCommandApproval","supportsFileReadApproval","supportsFileChangeApproval",
            "supportsApplyPatchApproval","approvalsHaveNativeRequestIds","approvalCallbacksAreLiveOnly","approvalsCanOriginateFromSubagents"]),
        "planning":flags(&["emitsPlanUpdated","emitsTodoList","emitsProposedPlan","supportsStructuredQuestions","planDeltasHaveItemIds"]),
        "subagents":flags(&["supportsSubagents","exposesSubagentThreadIds","emitsSubagentLifecycle",
            "canWaitForSubagents","canCloseSubagents","canForkSubagentThread"]),
        "context":context,
        "checkpointing":flags(&["appCanCheckpointFilesystem","supportsNestedCheckpointScopes",
            "providerCanRollbackConversation","providerRollbackReturnsSnapshot","providerCanReadConversationSnapshot"]),
        "identity":{"nativeThreadIds":"strong","nativeTurnIds":"none","nativeItemIds":"none","nativeRequestIds":"none"},
        "runtimePolicy":{"enforcement":"client-boundary"}
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn matching_registration_is_readable_and_never_reseeds_partial_or_foreign_scope() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let command = Uuid::new_v4();
        let send = PreviewSend::new(project, thread, command, "Generated text").unwrap();
        let foreign = PreviewSend::new(Uuid::new_v4(), thread, command, "Generated text").unwrap();
        let now = Timestamp::new("2026-12-07T01:31:00.000Z");
        let later = Timestamp::new("2026-12-07T01:31:01.000Z");

        assert!(require_registered(&store, &send).is_err());
        assert!(require_scope(&store, project, thread).is_err());
        seed(&store, &send, &now).unwrap();
        require_registered(&store, &send).unwrap();
        require_scope(&store, project, thread).unwrap();
        let tx = store.connection().unchecked_transaction().unwrap();
        require_scope(&store, project, thread).unwrap();
        tx.commit().unwrap();
        seed(&store, &send, &later).unwrap();
        assert!(seed(&store, &foreign, &now).is_err());
        assert!(require_registered(&store, &foreign).is_err());
        let created: String = store
            .connection()
            .query_row(
                "SELECT created_at FROM orchestration_v2_projection_threads WHERE thread_id=?1",
                [send.thread.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(created, now.as_str());

        store.connection().execute(
            "DELETE FROM orchestration_v2_projection_provider_sessions WHERE provider_session_id=?1",
            [send.provider_session.as_str()],
        ).unwrap();
        assert!(require_registered(&store, &send).is_err());
        assert!(seed(&store, &send, &now).is_err());
        let count: usize = store
            .connection()
            .query_row(
                "SELECT count(*) FROM orchestration_v2_projection_provider_sessions",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn failed_session_insert_rolls_back_new_thread() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let send = PreviewSend::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            "Generated text",
        )
        .unwrap();
        let now = Timestamp::new("2026-12-07T01:31:00.000Z");
        store
            .connection()
            .execute_batch(
                "CREATE TRIGGER refuse_preview_session
             BEFORE INSERT ON orchestration_v2_projection_provider_sessions
             BEGIN SELECT RAISE(ABORT,'disposable injected failure'); END;",
            )
            .unwrap();
        assert!(seed(&store, &send, &now).is_err());
        let count: usize = store
            .connection()
            .query_row(
                "SELECT count(*) FROM orchestration_v2_projection_threads",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }
}
