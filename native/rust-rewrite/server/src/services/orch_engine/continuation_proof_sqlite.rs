//! Reusable ordinary-root predecessor proof. Admission must repeat this read
//! on its own writer transaction before modifying any projection.

use rusqlite::{Connection, Params, params};
use serde_json::{Value, json};
use uuid::{Uuid, Variant, Version};

use super::super::orchestration::db::{StoreError, Stored};
use super::ids::{ProviderInstanceId, ProviderThreadId, RunId, ThreadId};
use super::project_preview::{PREVIEW_INSTANCE, PREVIEW_MODEL};

const FIXTURE_CWD: &str = "/fixture-not-executed";
const MAX_BYTES: i64 = 128 * 1024;
const MAX_SAFE_ORDINAL: u64 = 9_007_199_254_740_991;
const MAX_DEFERRED_CHECKPOINTS: usize = 64;

#[derive(Debug, Eq, PartialEq)]
pub struct ContinuationProof {
    pub prior_run_id: RunId,
    pub prior_ordinal: u64,
    pub item_ordinal: u64,
    pub provider_thread: Value,
    pub provider_thread_raw: String,
}

/// The wire variant is opt-in and fixture-only. It is not a looser check
/// for the existing generated identity, and it is not provider resume.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum PreviewIdentity {
    Generated,
    #[cfg(test)]
    Wire,
}

impl PreviewIdentity {
    fn provider_thread(self, thread: &str) -> String {
        match self {
            Self::Generated => format!("fixture-project:provider-thread:{thread}"),
            #[cfg(test)]
            Self::Wire => format!("wire-acp:fixture-project:provider-session:{thread}"),
        }
    }

    pub(super) fn native_thread(self, thread: &str) -> String {
        match self {
            Self::Generated => thread.to_owned(),
            #[cfg(test)]
            Self::Wire => format!("wire-preview-native:{thread}"),
        }
    }

    fn requires_exact_wire_turn(self, _turn: &Value, _turn_id: &str, _attempt: &str) -> bool {
        match self {
            Self::Generated => true,
            #[cfg(test)]
            Self::Wire => require_wire_turn_ref(_turn, _turn_id, _attempt, 1),
        }
    }

    pub(super) fn matches_recorded_binding(self, _thread: &ThreadId, _record: &Value) -> bool {
        match self {
            Self::Generated => true,
            #[cfg(test)]
            Self::Wire => {
                let thread = _thread.as_str();
                _record["providerSessionId"] == format!("fixture-project:provider-session:{thread}")
                    && _record["nativeThreadRef"]
                        == json!({"driver":"acp","nativeId":self.native_thread(thread),"strength":"strong"})
            }
        }
    }

    pub(super) fn require(
        self,
        project: &str,
        thread: &ThreadId,
        instance: &ProviderInstanceId,
        provider_thread: &ProviderThreadId,
    ) -> Stored<()> {
        let thread = thread.as_str();
        if ![project, thread].into_iter().all(|raw| {
            Uuid::try_parse(raw).is_ok_and(|id| {
                id.get_version() == Some(Version::Random)
                    && id.get_variant() == Variant::RFC4122
                    && id.to_string() == raw
            })
        }) || instance.as_str() != PREVIEW_INSTANCE
            || provider_thread.as_str() != self.provider_thread(thread)
        {
            return Err(refused());
        }
        Ok(())
    }
}

#[cfg(test)]
pub(super) fn require_wire_turn_ref(
    turn: &Value,
    turn_id: &str,
    attempt: &str,
    ordinal: u64,
) -> bool {
    matches!(ordinal, 1 | 2)
        && turn["id"] == turn_id
        && turn["runAttemptId"] == attempt
        && turn["ordinal"].as_u64() == Some(ordinal)
        && turn.get("nativeTurnRef") == Some(&Value::Null)
        && turn_id == format!("acp-text-turn:{attempt}:{ordinal}")
}

pub(super) fn require_generated_scope(
    project: &str,
    thread: &ThreadId,
    instance: &ProviderInstanceId,
    provider_thread: &ProviderThreadId,
) -> Stored<()> {
    PreviewIdentity::Generated.require(project, thread, instance, provider_thread)
}

pub(super) fn prove_preview_continuation(
    conn: &Connection,
    project: &str,
    thread: &ThreadId,
    instance: &ProviderInstanceId,
    provider_thread: &ProviderThreadId,
    identity: PreviewIdentity,
) -> Stored<ContinuationProof> {
    identity.require(project, thread, instance, provider_thread)?;
    let thread = thread.as_str();
    let instance = instance.as_str();
    let native = provider_thread.as_str();

    let (app_raw, app_at, runtime, interaction): (String, String, String, String) = conn
        .query_row(
            "SELECT payload_json, updated_at, runtime_mode, interaction_mode
             FROM orchestration_v2_projection_threads
             WHERE thread_id=?1 AND project_id=?2 AND default_provider=?3
               AND provider_instance_id=?3 AND active_provider_thread_id=?4
               AND archived_at IS NULL AND deleted_at IS NULL AND fork_run_ids_json IS NULL
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
            params![thread, project, instance, native, MAX_BYTES],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|_| refused())?;
    let app = decode(&app_raw)?;
    if !fields(
        &app,
        &[
            ("id", thread),
            ("projectId", project),
            ("providerInstanceId", instance),
            ("activeProviderThreadId", native),
            ("runtimeMode", &runtime),
            ("interactionMode", &interaction),
            ("updatedAt", &app_at),
        ],
    ) || !required_null(
        &app,
        &["archivedAt", "deletedAt", "forkedFrom", "worktreePath"],
    ) || !null_or_absent(
        &app,
        &[
            "activeRunId",
            "delegatedFrom",
            "handoff",
            "linkOrigin",
            "workflowRun",
        ],
    ) || app.get("lineage").is_some_and(|lineage| {
        lineage["rootThreadId"] != thread
            || !required_null(lineage, &["parentThreadId", "relationshipToParent"])
            || !null_or_absent(lineage, &["sideChat"])
    }) {
        return Err(refused());
    }

    // Filter the selected maximum row, never find "the latest terminal" by
    // first filtering states and accidentally admitting behind a newer run.
    let (run_id, ordinal, terminal, settled_at, run_raw): (String, u64, String, String, String) =
        conn.query_row(
            "SELECT run_id, ordinal, status, completed_at, payload_json
             FROM orchestration_v2_projection_runs
             WHERE thread_id=?1 AND provider=?2 AND provider_instance_id=?2 AND provider_thread_id=?3
               AND ordinal=(SELECT MAX(ordinal) FROM orchestration_v2_projection_runs WHERE thread_id=?1)
               AND status IN ('completed','interrupted') AND completed_at IS NOT NULL
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?4",
            params![thread, instance, native, MAX_BYTES],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        ).map_err(|_| refused())?;
    if !(1..MAX_SAFE_ORDINAL).contains(&ordinal) || !entity(&run_id) {
        return Err(refused());
    }
    let settled = utc(&settled_at)?;
    if utc(&app_at)? < settled {
        return Err(refused());
    }

    let run = decode(&run_raw)?;
    let root = id(&run, "rootNodeId")?;
    let attempt_id = id(&run, "activeAttemptId")?;
    if !fields(
        &run,
        &[
            ("id", &run_id),
            ("threadId", thread),
            ("providerThreadId", native),
            ("providerInstanceId", instance),
            ("status", &terminal),
            ("completedAt", &settled_at),
        ],
    ) || run["ordinal"].as_u64() != Some(ordinal)
        || run["modelSelection"]["instanceId"] != instance
        || run["modelSelection"]["model"] != PREVIEW_MODEL
        || !required_null(&run, &["queuePosition", "contextHandoffId"])
        || !null_or_absent(&run, &["delegatedTaskId", "restartContinuationOfRunId"])
    {
        return Err(refused());
    }

    let provider_thread_raw: String = conn
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_threads
         WHERE provider_thread_id=?1 AND thread_id=?2 AND provider=?3 AND provider_instance_id=?3
           AND driver='acp' AND status='idle' AND owner_node_id IS NULL
           AND first_run_ordinal=1 AND last_run_ordinal=?4 AND updated_at=?5
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
            params![native, thread, instance, ordinal, settled_at, MAX_BYTES],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    let provider_thread = decode(&provider_thread_raw)?;
    let session = id(&provider_thread, "providerSessionId")?;
    if session != format!("fixture-project:provider-session:{thread}")
        || !fields(
            &provider_thread,
            &[
                ("id", native),
                ("appThreadId", thread),
                ("providerInstanceId", instance),
                ("driver", "acp"),
                ("status", "idle"),
                ("updatedAt", &settled_at),
            ],
        )
        || provider_thread["firstRunOrdinal"].as_u64() != Some(1)
        || provider_thread["lastRunOrdinal"].as_u64() != Some(ordinal)
        || provider_thread["nativeThreadRef"]
            != json!({"driver":"acp","nativeId":identity.native_thread(thread),"strength":"strong"})
        || utc(id(&provider_thread, "createdAt")?)? > settled
        || !required_null(
            &provider_thread,
            &["ownerNodeId", "forkedFrom", "nativeConversationHeadRef"],
        )
        || !null_or_absent(
            &provider_thread,
            &["contextUsage", "goal", "nativeMetadata"],
        )
        || !empty(&provider_thread["handoffIds"])
        || !provider_thread
            .get("pendingBackgroundTasks")
            .is_none_or(empty)
    {
        return Err(refused());
    }
    let session_record = load(
        conn,
        "SELECT s.payload_json FROM orchestration_v2_projection_provider_sessions s
         INNER JOIN orchestration_v2_projection_provider_threads p
           ON p.provider_session_id=s.provider_session_id
         WHERE p.provider_thread_id=?1 AND s.provider_session_id=?2 AND s.thread_id=?3
           AND s.provider=?4 AND s.provider_instance_id=?4 AND s.driver='acp' AND s.status='ready'
           AND typeof(s.payload_json)='text' AND octet_length(s.payload_json)<=?5",
        params![native, session, thread, instance, MAX_BYTES],
    )?;
    if !fields(
        &session_record,
        &[
            ("id", session),
            ("providerInstanceId", instance),
            ("status", "ready"),
            ("driver", "acp"),
            ("cwd", FIXTURE_CWD),
        ],
    ) || !null_or_absent(&session_record, &["lastError"])
    {
        return Err(refused());
    }

    require_settled_projection(
        conn,
        Terminal {
            identity,
            thread,
            native,
            instance,
            run: &run_id,
            root,
            attempt: attempt_id,
            ordinal,
            status: &terminal,
            settled_at: &settled_at,
        },
    )?;
    require_no_competing_work(conn, thread, native, ordinal)?;

    let max_item: u64 = conn
        .query_row(
            "SELECT MAX(ordinal) FROM (
                 SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
                 UNION ALL
                 SELECT MAX(ordinal) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
             )",
            [thread],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    if !(1..MAX_SAFE_ORDINAL).contains(&max_item) {
        return Err(refused());
    }
    Ok(ContinuationProof {
        prior_run_id: RunId::new(run_id),
        prior_ordinal: ordinal,
        item_ordinal: max_item + 1,
        provider_thread,
        provider_thread_raw,
    })
}

struct Terminal<'a> {
    identity: PreviewIdentity,
    thread: &'a str,
    native: &'a str,
    instance: &'a str,
    run: &'a str,
    root: &'a str,
    attempt: &'a str,
    ordinal: u64,
    status: &'a str,
    settled_at: &'a str,
}

fn require_settled_projection(conn: &Connection, t: Terminal<'_>) -> Stored<()> {
    let Terminal {
        identity,
        thread,
        native,
        instance,
        run,
        root,
        attempt,
        ordinal,
        status,
        settled_at,
    } = t;
    let (attempt_raw, attempt_turn, node_raw, node_turn): (
        String,
        Option<String>,
        String,
        Option<String>,
    ) = conn
        .query_row(
            "SELECT a.payload_json, a.provider_turn_id, n.payload_json, n.provider_turn_id
             FROM orchestration_v2_projection_run_attempts a
             INNER JOIN orchestration_v2_projection_nodes n ON n.node_id=a.root_node_id
             WHERE a.attempt_id=?1 AND a.run_id=?2 AND a.thread_id=?3 AND n.thread_id=?3
               AND n.run_id=?2 AND a.root_node_id=?4 AND n.root_node_id=?4
               AND a.provider_thread_id=?5 AND n.provider_thread_id=?5
               AND a.provider=?6 AND a.provider_instance_id=?6
               AND a.status=?7 AND n.status=?7 AND n.completed_at=?8 AND a.attempt_ordinal=1
               AND n.kind='root_turn' AND n.parent_node_id IS NULL AND n.runtime_request_id IS NULL
               AND typeof(a.payload_json)='text' AND octet_length(a.payload_json)<=?9
               AND typeof(n.payload_json)='text' AND octet_length(n.payload_json)<=?9",
            params![
                attempt, run, thread, root, native, instance, status, settled_at, MAX_BYTES
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|_| refused())?;
    let attempt_record = decode(&attempt_raw)?;
    let node = decode(&node_raw)?;
    if !fields(
        &attempt_record,
        &[
            ("id", attempt),
            ("runId", run),
            ("rootNodeId", root),
            ("providerThreadId", native),
            ("providerInstanceId", instance),
            ("reason", "initial"),
            ("status", status),
            ("completedAt", settled_at),
        ],
    ) || attempt_record["attemptOrdinal"].as_u64() != Some(1)
        || attempt_record.get("providerTurnId") != Some(&json!(attempt_turn))
        || !fields(
            &node,
            &[
                ("id", root),
                ("rootNodeId", root),
                ("runId", run),
                ("threadId", thread),
                ("providerThreadId", native),
                ("status", status),
                ("kind", "root_turn"),
                ("completedAt", settled_at),
            ],
        )
        || node["countsForRun"] != true
        || node.get("providerTurnId") != Some(&json!(node_turn))
        || !required_null(&node, &["parentNodeId", "runtimeRequestId"])
    {
        return Err(refused());
    }
    // The narrow preview binds exactly one provider turn per app run on one
    // reusable provider thread; its sequence is not the attempt ordinal.
    let (turn_id, start, end, turn_raw): (String, String, String, String) = conn.query_row(
        "SELECT provider_turn_id, started_at, completed_at, payload_json
         FROM orchestration_v2_projection_provider_turns
         WHERE provider_thread_id=?1 AND ordinal=?2 AND thread_id=?3 AND node_id=?4
           AND run_attempt_id=?5 AND status=?6 AND started_at IS NOT NULL AND completed_at IS NOT NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![native, ordinal, thread, root, attempt, status, MAX_BYTES],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).map_err(|_| refused())?;
    let turn = decode(&turn_raw)?;
    if !entity(&turn_id)
        || !identity.requires_exact_wire_turn(&turn, &turn_id, attempt)
        || [attempt_turn, node_turn]
            .iter()
            .flatten()
            .any(|id| id != &turn_id)
        || !fields(
            &turn,
            &[
                ("id", &turn_id),
                ("providerThreadId", native),
                ("nodeId", root),
                ("runAttemptId", attempt),
                ("status", status),
                ("startedAt", &start),
                ("completedAt", &end),
            ],
        )
        || turn["ordinal"].as_u64() != Some(ordinal)
        || turn.get("promptDropped").is_some()
        || utc(&start)? > utc(&end)?
        || utc(&end)? > utc(settled_at)?
    {
        return Err(refused());
    }
    Ok(())
}

fn require_no_competing_work(
    conn: &Connection,
    thread: &str,
    native: &str,
    ordinal: u64,
) -> Stored<()> {
    let busy: bool = conn
        .query_row(
            "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_projection_runs
             WHERE thread_id=?1 AND status NOT IN ('completed','interrupted')
            UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads
             WHERE thread_id=?1 AND provider_thread_id!=?2
            UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns
             WHERE thread_id=?1 AND (provider_thread_id!=?2 OR ordinal>?3
               OR status NOT IN ('completed','interrupted'))
            UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1
            UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox
             WHERE thread_id=?1 AND status IN ('running','failed')
         )",
            params![thread, native, ordinal],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    if busy {
        return Err(refused());
    }

    // Completion and interruption both enqueue a checkpoint intent. Preview
    // never executes it. Permit only an exact untouched intent scoped to an
    // already terminal run's own root checkpoint, not arbitrary pending work.
    let mut query = conn.prepare(
        "SELECT effect_id,command_id,effect_type,
            CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?2 THEN payload_json END,
            attempt_count,lease_owner,lease_expires_at,completed_at,last_error
         FROM orchestration_v2_effect_outbox
         WHERE thread_id=?1 AND status='pending' LIMIT ?3",
    ).map_err(|_| refused())?;
    let mut rows = query
        .query(params![thread, MAX_BYTES, MAX_DEFERRED_CHECKPOINTS + 1])
        .map_err(|_| refused())?;
    let mut seen = 0;
    while let Some(row) = rows.next().map_err(|_| refused())? {
        seen += 1;
        if seen > MAX_DEFERRED_CHECKPOINTS
            || row.get::<_, String>(2)? != "checkpoint.capture"
            || row.get::<_, u64>(4)? != 0
            || (5..=8).any(|column| !matches!(row.get::<_, Option<String>>(column), Ok(None)))
        {
            return Err(refused());
        }
        let payload = decode(&row.get::<_, String>(3).map_err(|_| refused())?)?;
        let checkpoint_run = id(&payload, "runId")?;
        let checkpoint_scope = id(&payload, "scopeId")?;
        let effect = format!("effect:checkpoint.capture:{checkpoint_run}");
        if payload
            != json!({"type":"checkpoint.capture","runId":checkpoint_run,"scopeId":checkpoint_scope})
            || row.get::<_, String>(0)? != effect
            || row.get::<_, String>(1)? != format!("command:{effect}")
        {
            return Err(refused());
        }
        conn.query_row(
            "SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes s
             INNER JOIN orchestration_v2_projection_runs r ON r.run_id=s.run_id AND r.thread_id=s.thread_id
             WHERE s.scope_id=?1 AND s.run_id=?2 AND s.thread_id=?3 AND s.provider_thread_id=?4
               AND r.provider_thread_id=?4 AND r.status IN ('completed','interrupted')
               AND s.kind='root_run' AND s.parent_scope_id IS NULL AND s.ordinal_within_parent=0
               AND s.advances_app_run_count=1
               AND CASE WHEN json_valid(s.payload_json) AND octet_length(s.payload_json)<=?5
                   THEN json_extract(s.payload_json,'$.cwd')=?6 ELSE 0 END
               AND CASE WHEN json_valid(r.payload_json) AND octet_length(r.payload_json)<=?5
                   THEN json_extract(r.payload_json,'$.rootNodeId')=s.node_id ELSE 0 END",
            params![checkpoint_scope, checkpoint_run, thread, native, MAX_BYTES, FIXTURE_CWD],
            |_| Ok(()),
        ).map_err(|_| refused())?;
    }
    Ok(())
}

fn load(conn: &Connection, sql: &str, args: impl Params) -> Stored<Value> {
    let raw: String = conn
        .query_row(sql, args, |row| row.get(0))
        .map_err(|_| refused())?;
    decode(&raw)
}

fn decode(raw: &str) -> Stored<Value> {
    let value: Value = serde_json::from_str(raw).map_err(|_| refused())?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(refused())
    }
}

fn fields(value: &Value, expected: &[(&str, &str)]) -> bool {
    expected
        .iter()
        .all(|&(key, text)| value[key].as_str() == Some(text))
}

fn id<'a>(value: &'a Value, key: &str) -> Stored<&'a str> {
    value[key]
        .as_str()
        .filter(|text| entity(text))
        .ok_or_else(refused)
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn utc(value: &str) -> Stored<jiff::Timestamp> {
    if value.len() > 35 || !value.ends_with('Z') {
        return Err(refused());
    }
    value.parse().map_err(|_| refused())
}

fn empty(value: &Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

fn required_null(value: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| value.get(*key) == Some(&Value::Null))
}

fn null_or_absent(value: &Value, keys: &[&str]) -> bool {
    keys.iter()
        .all(|key| value.get(*key).is_none_or(Value::is_null))
}

fn refused() -> StoreError {
    StoreError("ordinary continuation predecessor is unavailable or not reusable".into())
}
