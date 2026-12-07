//! Read one exact second generated Send without changing durable state.
//! This is not a history scan, transport authorization, or proof that an
//! adapter is currently running.

use serde_json::Value;

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    command::ServerCommand,
    continuation_proof_sqlite::require_generated_scope,
    continuation_sqlite::{ContinuationRequest, checked_replay},
    first_send_sqlite::{FirstSendOutcome, project_bound_send_outcome},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    project_preview::PREVIEW_MODEL,
};

/// Read a second generated Send by its fully bound command and identities.
/// The receipt and outcome are checked in one snapshot. In particular, a
/// newer run's reply or partial output cannot stand in for this Send.
pub fn read_second_send_outcome(
    store: &Store,
    command: &ServerCommand,
    request: &ContinuationRequest<'_>,
) -> Stored<Option<FirstSendOutcome>> {
    require_generated_scope(
        request.project.as_str(),
        request.thread,
        request.target.instance,
        request.target.provider_thread,
    )?;
    if request.prior_ordinal != 1
        || request.model.get("model").and_then(Value::as_str) != Some(PREVIEW_MODEL)
    {
        return Err(refused());
    }
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| refused())?;
    let tx = if store.connection().is_autocommit() {
        Some(
            store
                .connection()
                .unchecked_transaction()
                .map_err(|_| refused())?,
        )
    } else {
        None
    };
    let outcome = if checked_replay(store, command, &dispatch, request)?.is_some() {
        Some(project_bound_send_outcome(
            store,
            &dispatch,
            &request.target,
            request.model,
            2,
        )?)
    } else {
        None
    };
    if let Some(tx) = tx {
        tx.commit().map_err(|_| refused())?;
    }
    Ok(outcome)
}

/// Read the isolated wire Send without reopening a provider session. The
/// wire receipt and both native bindings must agree in the same snapshot.
#[cfg(test)]
pub(crate) fn read_wire_second_send_outcome(
    store: &Store,
    command: &ServerCommand,
    request: &ContinuationRequest<'_>,
) -> Stored<Option<FirstSendOutcome>> {
    use super::{
        continuation_proof_sqlite::PreviewIdentity, continuation_sqlite::checked_replay_for,
    };

    let identity = PreviewIdentity::Wire;
    identity.require(
        request.project.as_str(),
        request.thread,
        request.target.instance,
        request.target.provider_thread,
    )?;
    if request.prior_ordinal != 1
        || request.model.get("model").and_then(Value::as_str) != Some(PREVIEW_MODEL)
    {
        return Err(wire_refused());
    }
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| wire_refused())?;
    let conn = store.connection();
    let tx = if conn.is_autocommit() {
        Some(conn.unchecked_transaction().map_err(|_| wire_refused())?)
    } else {
        None
    };
    let outcome = if checked_replay_for(store, command, &dispatch, request, identity)?.is_some() {
        let outcome =
            project_bound_send_outcome(store, &dispatch, &request.target, request.model, 2)
                .map_err(|_| wire_refused())?;
        let thread = request.thread.as_str();
        let prior_prefix = format!("fixture-project:run:{thread}:");
        let prior_suffix = request
            .prior_run
            .as_str()
            .strip_prefix(&prior_prefix)
            .filter(|suffix| {
                uuid::Uuid::try_parse(suffix).is_ok_and(|id| {
                    id.get_version() == Some(uuid::Version::Random)
                        && id.get_variant() == uuid::Variant::RFC4122
                        && id.to_string() == *suffix
                })
            })
            .ok_or_else(wire_refused)?;
        let prior_status: String = conn
            .query_row(
                "SELECT status FROM orchestration_v2_projection_runs
                 WHERE run_id=?1 AND thread_id=?2 AND provider_thread_id=?3
                   AND ordinal=1 AND status IN ('completed','interrupted')",
                rusqlite::params![
                    request.prior_run.as_str(),
                    thread,
                    request.target.provider_thread.as_str()
                ],
                |row| row.get(0),
            )
            .map_err(|_| wire_refused())?;
        let prior_attempt = format!("fixture-project:attempt:{thread}:{prior_suffix}");
        let prior_root = format!("fixture-project:root:{thread}:{prior_suffix}");
        require_wire_turn(
            conn,
            request,
            &prior_attempt,
            &prior_root,
            1,
            Some(&prior_status),
        )?;

        let terminal = match &outcome {
            FirstSendOutcome::Pending => None,
            FirstSendOutcome::Interrupted => Some("interrupted"),
            FirstSendOutcome::Completed { .. } => Some("completed"),
        };
        let attempt = request.target.attempt.as_str();
        require_wire_turn(
            conn,
            request,
            attempt,
            request.target.root.as_str(),
            2,
            terminal,
        )?;
        if matches!(&outcome, FirstSendOutcome::Completed { .. }) {
            let reply_id: String = conn
                .query_row(
                    "SELECT message_id FROM orchestration_v2_projection_messages
                     WHERE run_id=?1 AND thread_id=?2 AND node_id=?3 AND role='assistant'",
                    rusqlite::params![
                        request.target.run.as_str(),
                        thread,
                        request.target.root.as_str()
                    ],
                    |row| row.get(0),
                )
                .map_err(|_| wire_refused())?;
            if reply_id != format!("acp-text-reply:acp-text-turn:{attempt}:2") {
                return Err(wire_refused());
            }
        }
        Some(outcome)
    } else {
        None
    };
    if let Some(tx) = tx {
        tx.commit().map_err(|_| wire_refused())?;
    }
    Ok(outcome)
}

#[cfg(test)]
fn require_wire_turn(
    conn: &rusqlite::Connection,
    request: &ContinuationRequest<'_>,
    attempt: &str,
    root: &str,
    ordinal: u64,
    terminal: Option<&str>,
) -> Stored<()> {
    const MAX: usize = 16 * 1024;
    let thread = request.thread.as_str();
    let provider_thread = request.target.provider_thread.as_str();
    let turn = format!("acp-text-turn:{attempt}:{ordinal}");
    let mut query = conn
        .prepare(
            "SELECT provider_turn_id, node_id, run_attempt_id, ordinal, status,
                    CASE WHEN length(CAST(payload_json AS BLOB)) <= ?6 THEN payload_json END
             FROM orchestration_v2_projection_provider_turns
             WHERE thread_id=?1 AND provider_thread_id=?2
               AND (run_attempt_id=?3 OR provider_turn_id=?4 OR ordinal=?5)
             LIMIT 2",
        )
        .map_err(|_| wire_refused())?;
    let mut rows = query
        .query(rusqlite::params![
            thread,
            provider_thread,
            attempt,
            turn,
            ordinal,
            MAX
        ])
        .map_err(|_| wire_refused())?;
    let Some(row) = rows.next().map_err(|_| wire_refused())? else {
        // Ordinary Start first projects Running; it can legitimately have
        // no provider observation yet. A terminal run cannot.
        return if terminal.is_none() {
            Ok(())
        } else {
            Err(wire_refused())
        };
    };
    let (id, node, bound_attempt, bound_ordinal, status, payload): (
        String,
        String,
        String,
        u64,
        String,
        String,
    ) = (
        row.get(0).map_err(|_| wire_refused())?,
        row.get(1).map_err(|_| wire_refused())?,
        row.get(2).map_err(|_| wire_refused())?,
        row.get(3).map_err(|_| wire_refused())?,
        row.get(4).map_err(|_| wire_refused())?,
        row.get(5).map_err(|_| wire_refused())?,
    );
    let payload: Value = serde_json::from_str(&payload).map_err(|_| wire_refused())?;
    if id != turn
        || node != root
        || bound_attempt != attempt
        || bound_ordinal != ordinal
        || !matches!(status.as_str(), "running" | "completed" | "interrupted")
        || terminal.is_some_and(|terminal| status != terminal)
        || payload["id"] != id
        || payload["nodeId"] != root
        || payload["runAttemptId"] != attempt
        || payload["providerThreadId"] != provider_thread
        || payload["ordinal"].as_u64() != Some(ordinal)
        || payload["status"] != status
        || payload.get("nativeTurnRef") != Some(&Value::Null)
        || payload["nativeThreadRef"]
            != serde_json::json!({
                "driver": "acp", "nativeId": format!("wire-preview-native:{thread}"), "strength": "strong"
            })
        || rows.next().map_err(|_| wire_refused())?.is_some()
    {
        return Err(wire_refused());
    }
    Ok(())
}

#[cfg(test)]
fn wire_refused() -> StoreError {
    StoreError("ordinary second send outcome is outside the wire fixture scope".into())
}

fn refused() -> StoreError {
    StoreError("ordinary second send outcome is outside the generated scope".into())
}
