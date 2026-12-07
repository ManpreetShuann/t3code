//! Immutable first Send facts for an explicitly retained, owned ACP store.
//! These are recovery evidence, not a live provider handle or permission to
//! access the captured working directory or start another session.

use std::path::Path;

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::services::orchestration::db::{StoreError, Stored};

use super::{
    bound_acp_model_policy::{BoundAcpModelPreference, authorize_first_model},
    bound_acp_owned_store::is_retained_bound_acp_thread,
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    first_send_sqlite::FirstSendRequest,
    ids::{
        CheckpointScopeId, MessageId, NodeId, ProjectId, ProviderInstanceId, ProviderSessionId,
        ProviderThreadId, RunAttemptId, RunId, ThreadId, Timestamp,
    },
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
};

const WIRE_VERSION: u64 = 1;
// The underlying admitted prompt is at most 64 KiB, the binding shapes
// are separately limited, and JSON string escaping can expand the prompt.
const MAX_RETAINED_BYTES: i64 = 576 * 1024;

/// Installed only by the opt-in retained bootstrap, not normal migrations.
pub(super) const RETAINED_SEND_SCHEMA: &str = "
    CREATE TABLE bound_acp_retained_send (
        thread_id TEXT PRIMARY KEY NOT NULL,
        project_id TEXT NOT NULL,
        command_id TEXT UNIQUE NOT NULL,
        wire_version INTEGER NOT NULL CHECK (wire_version=1),
        payload_json TEXT NOT NULL
    );
";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RetainedSendWire {
    version: u64,
    project: ProjectId,
    thread: ThreadId,
    instance: ProviderInstanceId,
    session: ProviderSessionId,
    provider_thread: ProviderThreadId,
    native_session: String,
    cwd: String,
    ready: Value,
    idle: Value,
    command: Value,
    model: Map<String, Value>,
    run: RunId,
    attempt: RunAttemptId,
    root: NodeId,
    message: MessageId,
    checkpoint_scope: CheckpointScopeId,
    accepted_at: Timestamp,
}

pub(super) struct RetainedBoundAcpSend {
    pub(super) project: ProjectId,
    pub(super) thread: ThreadId,
    pub(super) instance: ProviderInstanceId,
    pub(super) session: ProviderSessionId,
    pub(super) provider_thread: ProviderThreadId,
    pub(super) native_session: String,
    pub(super) cwd: String,
    pub(super) ready: Value,
    pub(super) idle: Value,
    pub(super) command: ServerCommand,
    pub(super) model: Map<String, Value>,
    pub(super) run: RunId,
    pub(super) attempt: RunAttemptId,
    pub(super) root: NodeId,
    pub(super) message: MessageId,
    pub(super) checkpoint_scope: CheckpointScopeId,
    pub(super) accepted_at: Timestamp,
}

/// Store the exact admitted input, once, in the same transaction as its
/// command/events/projections/outbox. This function never creates schema.
pub(super) fn persist_retained_bound_acp_send_in(
    tx: &Transaction<'_>,
    bound: &BoundAcpStart,
    command: &ServerCommand,
    request: &FirstSendRequest<'_>,
) -> Stored<()> {
    if !is_retained_bound_acp_thread(tx, bound.project(), bound.thread(), bound.instance())? {
        return Ok(());
    }
    if bound.thread() != request.thread
        || bound.provider_thread() != request.target.provider_thread
        || bound.instance() != request.target.instance
        || bound.idle() != request.provider_template
    {
        return Err(conflict());
    }
    let mut original_command = command.body().clone();
    if original_command
        .insert("type".into(), Value::from(command.type_tag()))
        .is_some()
    {
        return Err(conflict());
    }
    let wire = RetainedSendWire {
        version: WIRE_VERSION,
        project: bound.project().clone(),
        thread: bound.thread().clone(),
        instance: bound.instance().clone(),
        session: bound.session().clone(),
        provider_thread: bound.provider_thread().clone(),
        native_session: bound.native_session().to_owned(),
        cwd: bound.cwd().to_owned(),
        ready: bound.ready().clone(),
        idle: bound.idle().clone(),
        command: Value::Object(original_command),
        model: request.model.clone(),
        run: request.target.run.clone(),
        attempt: request.target.attempt.clone(),
        root: request.target.root.clone(),
        message: request.message.clone(),
        checkpoint_scope: request.target.checkpoint_scope.clone(),
        accepted_at: request.accepted_at.clone(),
    };
    let checked = wire.validate()?;
    if checked.command_id() != command.command_id() {
        return Err(conflict());
    }
    let payload = serde_json::to_string(&wire).map_err(|_| conflict())?;
    if payload.len() > MAX_RETAINED_BYTES as usize {
        return Err(conflict());
    }
    if tx
        .execute(
            "INSERT INTO bound_acp_retained_send
         (thread_id,project_id,command_id,wire_version,payload_json)
         VALUES (?1,?2,?3,?4,?5)",
            params![
                bound.thread().as_str(),
                bound.project().as_str(),
                command.command_id().as_str(),
                WIRE_VERSION,
                payload
            ],
        )
        .map_err(|_| conflict())?
        != 1
    {
        return Err(conflict());
    }
    Ok(())
}

/// Recover only inert evidence. The caller must independently establish the
/// retained lifecycle and revalidate this against ordinary receipts/events.
pub(super) fn read_retained_bound_acp_send(
    tx: &Transaction<'_>,
    project: &ProjectId,
    thread: &ThreadId,
) -> Stored<RetainedBoundAcpSend> {
    let (command_id, payload): (String, String) = tx
        .query_row(
            "SELECT command_id,payload_json FROM bound_acp_retained_send
             WHERE thread_id=?1 AND project_id=?2 AND wire_version=?3
               AND typeof(command_id)='text' AND octet_length(command_id)<=4096
               AND CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?4
                         AND json_valid(payload_json) THEN NOT EXISTS (
                     SELECT 1 FROM json_tree(payload_json)
                     WHERE typeof(key)='text' GROUP BY parent,key HAVING COUNT(*)>1
                   ) ELSE 0 END",
            params![
                thread.as_str(),
                project.as_str(),
                WIRE_VERSION,
                MAX_RETAINED_BYTES
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| conflict())?
        .ok_or_else(conflict)?;
    let wire: RetainedSendWire = serde_json::from_str(&payload).map_err(|_| conflict())?;
    let command = wire.validate()?;
    if &wire.thread != thread
        || &wire.project != project
        || command.command_id().as_str() != command_id
    {
        return Err(conflict());
    }
    Ok(RetainedBoundAcpSend {
        project: wire.project,
        thread: wire.thread,
        instance: wire.instance,
        session: wire.session,
        provider_thread: wire.provider_thread,
        native_session: wire.native_session,
        cwd: wire.cwd,
        ready: wire.ready,
        idle: wire.idle,
        command,
        model: wire.model,
        run: wire.run,
        attempt: wire.attempt,
        root: wire.root,
        message: wire.message,
        checkpoint_scope: wire.checkpoint_scope,
        accepted_at: wire.accepted_at,
    })
}

impl RetainedSendWire {
    fn validate(&self) -> Stored<ServerCommand> {
        if self.version != WIRE_VERSION
            || ![
                self.run.as_str(),
                self.attempt.as_str(),
                self.root.as_str(),
                self.checkpoint_scope.as_str(),
            ]
            .into_iter()
            .all(canonical_id)
        {
            return Err(conflict());
        }
        let binding = BoundAcpStart::capture(
            &self.project,
            &self.thread,
            &self.session,
            &self.instance,
            Path::new(&self.cwd),
            &self.ready,
            &self.idle,
        )
        .map_err(|_| conflict())?;
        if binding.provider_thread() != &self.provider_thread
            || binding.native_session() != self.native_session
        {
            return Err(conflict());
        }
        let accepted = timestamp(self.accepted_at.as_str()).ok_or_else(conflict)?;
        for row in [&self.ready, &self.idle] {
            if row["updatedAt"]
                .as_str()
                .and_then(timestamp)
                .is_none_or(|updated| updated > accepted)
            {
                return Err(conflict());
            }
        }
        let model = self
            .model
            .get("model")
            .and_then(Value::as_str)
            .ok_or_else(conflict)?;
        if self.model.len() != 2
            || self.model.get("instanceId").and_then(Value::as_str) != Some(self.instance.as_str())
            // Re-check the ID grammar, not a new assertion about the peer.
            || authorize_first_model(BoundAcpModelPreference::Exact(model), Some(model), true).is_err()
        {
            return Err(conflict());
        }
        let command = ServerCommand::decode_client(&self.command).map_err(|_| conflict())?;
        bind_ordinary_text_dispatch(&command, &self.thread, &self.message)
            .map_err(|_| conflict())?;
        Ok(command)
    }
}

fn timestamp(value: &str) -> Option<jiff::Timestamp> {
    (value.len() <= 64 && value.ends_with('Z'))
        .then(|| value.parse().ok())
        .flatten()
}

fn canonical_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn conflict() -> StoreError {
    StoreError("retained ACP Send provenance conflict".into())
}
