//! Private receipt of a staged peer's correlated ACP v2 acknowledgement.
//! Neither local Start success nor the absence of this receipt determines
//! what reached the peer. This never replays or settles a turn.

use rusqlite::{
    Connection, OptionalExtension, ToSql, Transaction, TransactionBehavior, named_params,
};
use uuid::Uuid;

use super::{
    PreviewError, PreviewSend, PreviewStore, identity::is_random_uuid, seed, wire_start::WireActive,
};
use crate::services::{
    orch_engine::run_fence_sqlite::require_current_running_attempt, orchestration::db::Store,
};

pub(super) fn ensure_table(db: &Store) -> Result<(), PreviewError> {
    db.connection()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS preview_wire_acknowledgements (
             command_id TEXT PRIMARY KEY,
             owner TEXT NOT NULL,
             project_id TEXT NOT NULL,
             thread_id TEXT NOT NULL,
             run_id TEXT NOT NULL,
             attempt_id TEXT NOT NULL,
             root_id TEXT NOT NULL,
             provider_instance_id TEXT NOT NULL,
             provider_session_id TEXT NOT NULL,
             provider_thread_id TEXT NOT NULL,
             provider_turn_id TEXT NOT NULL UNIQUE,
             ordinal INTEGER NOT NULL CHECK (ordinal IN (1,2)),
             effect_id TEXT NOT NULL
         ) STRICT, WITHOUT ROWID;",
        )
        .map_err(|_| PreviewError::State)
}

struct Scope<'a> {
    command: &'a str,
    owner: String,
    project: String,
    thread: &'a str,
    run: &'a str,
    attempt: &'a str,
    root: &'a str,
    instance: &'a str,
    session: &'a str,
    provider_thread: &'a str,
    turn: String,
    ordinal: i64,
    effect: String,
}

impl<'a> Scope<'a> {
    fn new(send: &'a PreviewSend, owner: Uuid, ordinal: usize) -> Result<Self, PreviewError> {
        let target = send.target();
        if !send.wire() || !is_random_uuid(owner) || !matches!(ordinal, 1 | 2) {
            return Err(PreviewError::State);
        }

        Ok(Self {
            command: send.command_id().as_str(),
            owner: owner.to_string(),
            project: send.project.to_string(),
            thread: send.thread_id().as_str(),
            run: target.run.as_str(),
            attempt: target.attempt.as_str(),
            root: target.root.as_str(),
            instance: target.instance.as_str(),
            session: send.provider_session.as_str(),
            provider_thread: target.provider_thread.as_str(),
            turn: format!("acp-text-turn:{}:{ordinal}", target.attempt.as_str()),
            ordinal: ordinal as i64,
            effect: send.effect_id().as_str().to_owned(),
        })
    }

    fn values(&self) -> [&dyn ToSql; 13] {
        [
            &self.command,
            &self.owner,
            &self.project,
            &self.thread,
            &self.run,
            &self.attempt,
            &self.root,
            &self.instance,
            &self.session,
            &self.provider_thread,
            &self.turn,
            &self.ordinal,
            &self.effect,
        ]
    }

    fn find(&self, db: &Connection) -> Result<bool, PreviewError> {
        let exact = db
            .query_row(
                "SELECT owner=?2 AND project_id=?3 AND thread_id=?4 AND run_id=?5
                 AND attempt_id=?6 AND root_id=?7 AND provider_instance_id=?8
                 AND provider_session_id=?9 AND provider_thread_id=?10
                 AND provider_turn_id=?11 AND ordinal=?12 AND effect_id=?13
             FROM preview_wire_acknowledgements
             WHERE command_id=?1",
                self.values(),
                |row| row.get::<_, bool>(0),
            )
            .optional()
            .map_err(|_| PreviewError::State)?;
        match exact {
            Some(false) => Err(PreviewError::State),
            other => Ok(other.is_some()),
        }
    }
}

/// Record bounded IDs for the live owner. A peer result that is lost before
/// this transaction commits is unknown after reopen, not proven undelivered.
pub(super) fn record(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &WireActive,
) -> Result<bool, PreviewError> {
    let scope = Scope::new(send, active.owner, active.progress_ordinal)?;
    if active.owner != store.owner
        || &active.thread != send.thread_id()
        || &active.command != send.command_id()
        || active.native_session != send.wire_native_session_id()
        || active.provider_turn.as_str() != scope.turn
        || !active.prompt_acknowledged()
    {
        return Err(PreviewError::State);
    }
    let tx = Transaction::new_unchecked(store.ack_db.connection(), TransactionBehavior::Immediate)
        .map_err(|_| PreviewError::State)?;
    require_message(&tx, &scope, send)?;
    if scope.find(&tx)? {
        return Ok(false);
    }
    seed::require_registered(&store.ack_db, send)?;
    let target = send.target();
    require_current_running_attempt(&tx, send.thread_id(), target.run, target.attempt)
        .map_err(|_| PreviewError::State)?;
    require_scope(&tx, &scope, &active.native_session)?;
    let inserted = tx
        .execute(
            "INSERT INTO preview_wire_acknowledgements
            (command_id,owner,project_id,thread_id,run_id,attempt_id,root_id,
             provider_instance_id,provider_session_id,provider_thread_id,
             provider_turn_id,ordinal,effect_id)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            scope.values(),
        )
        .map_err(|_| PreviewError::State)?;
    if inserted != 1 {
        return Err(PreviewError::State);
    }
    tx.commit().map_err(|_| PreviewError::State)?;
    Ok(true)
}

/// Read the exact persisted fact without relying on live progress or changing
/// state. The supplied old owner identity may differ from the current owner.
#[cfg(test)]
pub(super) fn recorded(
    store: &PreviewStore,
    send: &PreviewSend,
    prior_owner: Uuid,
    ordinal: usize,
) -> Result<bool, PreviewError> {
    let scope = Scope::new(send, prior_owner, ordinal)?;
    let tx = store
        .db
        .connection()
        .unchecked_transaction()
        .map_err(|_| PreviewError::State)?;
    let found = scope.find(&tx)?;
    if found {
        require_message(&tx, &scope, send)?;
    }
    tx.commit().map_err(|_| PreviewError::State)?;
    Ok(found)
}

fn require_message(
    tx: &Transaction<'_>,
    scope: &Scope<'_>,
    send: &PreviewSend,
) -> Result<(), PreviewError> {
    let found = tx.query_row(
        "SELECT EXISTS (
           SELECT 1 FROM orchestration_v2_projection_messages AS message
           WHERE message.message_id=:message AND message.thread_id=:thread
             AND message.run_id=:run AND message.node_id=:root
             AND message.role='user' AND message.streaming=0
             AND CASE WHEN typeof(message.payload_json)='text'
                         AND octet_length(message.payload_json)<=8192 AND json_valid(message.payload_json)
                 THEN json_extract(message.payload_json,'$.id')=:message
                  AND json_extract(message.payload_json,'$.text')=:text
                  AND json_extract(message.payload_json,'$.createdBy')='user'
                  AND json_extract(message.payload_json,'$.creationSource')='web'
                 ELSE 0 END
         )",
        named_params! {
            ":message": send.message.as_str(), ":text": send.prompt(),
            ":thread": scope.thread, ":run": scope.run, ":root": scope.root,
        },
        |row| row.get::<_, bool>(0),
    ).map_err(|_| PreviewError::State)?;
    if found {
        Ok(())
    } else {
        Err(PreviewError::State)
    }
}

fn require_scope(
    tx: &Transaction<'_>,
    scope: &Scope<'_>,
    native_session: &str,
) -> Result<(), PreviewError> {
    let found = tx.query_row(
        "SELECT EXISTS (
           SELECT 1
           FROM orchestration_v2_projection_runs AS run
           JOIN orchestration_v2_projection_threads AS app ON app.thread_id=run.thread_id
           JOIN orchestration_v2_projection_run_attempts AS attempt ON attempt.run_id=run.run_id
             AND attempt.thread_id=run.thread_id
           JOIN orchestration_v2_projection_nodes AS root ON root.node_id=attempt.root_node_id
             AND root.run_id=run.run_id AND root.thread_id=run.thread_id
           JOIN orchestration_v2_projection_provider_turns AS turn ON turn.run_attempt_id=attempt.attempt_id
             AND turn.thread_id=run.thread_id AND turn.node_id=root.node_id
           JOIN orchestration_v2_projection_provider_threads AS native ON native.provider_thread_id=turn.provider_thread_id
             AND native.thread_id=run.thread_id
           JOIN orchestration_v2_projection_provider_sessions AS session ON session.provider_session_id=native.provider_session_id
             AND session.thread_id=app.thread_id
           JOIN orchestration_command_receipts AS receipt ON receipt.command_id=:command
             AND receipt.aggregate_kind='thread' AND receipt.aggregate_id=app.thread_id
           JOIN orchestration_v2_effect_outbox AS start ON start.effect_id=:effect AND start.thread_id=app.thread_id
             AND start.command_id=receipt.command_id
           WHERE run.run_id=:run AND run.thread_id=:thread AND run.status='running'
             AND run.completed_at IS NULL AND run.ordinal=:ordinal
             AND run.provider_thread_id=:provider_thread AND run.provider_instance_id=:instance
             AND app.project_id=:project AND app.deleted_at IS NULL AND app.archived_at IS NULL
             AND app.active_provider_thread_id=:provider_thread AND app.provider_instance_id=:instance
             AND attempt.attempt_id=:attempt AND attempt.attempt_ordinal=1 AND attempt.status='running'
             AND attempt.provider_instance_id=:instance AND attempt.provider_thread_id=:provider_thread
             AND (attempt.provider_turn_id IS NULL OR attempt.provider_turn_id=:turn)
             AND root.node_id=:root AND root.root_node_id=:root AND root.parent_node_id IS NULL
             AND root.kind='root_turn' AND root.status='running' AND root.started_at IS NOT NULL
             AND root.completed_at IS NULL AND root.provider_thread_id=:provider_thread
             AND root.runtime_request_id IS NULL
             AND (root.provider_turn_id IS NULL OR root.provider_turn_id=:turn)
             AND turn.provider_turn_id=:turn AND turn.ordinal=:ordinal AND turn.status='running'
             AND turn.started_at IS NOT NULL AND turn.completed_at IS NULL
             AND CASE WHEN typeof(turn.payload_json)='text'
                         AND octet_length(turn.payload_json)<=32768 AND json_valid(turn.payload_json)
                 THEN json_extract(turn.payload_json,'$.id')=:turn
                  AND json_extract(turn.payload_json,'$.providerThreadId')=:provider_thread
                  AND json_extract(turn.payload_json,'$.runAttemptId')=:attempt
                  AND json_extract(turn.payload_json,'$.nodeId')=:root
                  AND json_extract(turn.payload_json,'$.ordinal')=:ordinal
                  AND json_extract(turn.payload_json,'$.status')='running'
                  AND json_extract(turn.payload_json,'$.nativeThreadRef.nativeId')=:native_session
                  AND json_extract(turn.payload_json,'$.nativeThreadRef.driver')='acp'
                  AND json_extract(turn.payload_json,'$.nativeThreadRef.strength')='strong'
                  AND json_type(turn.payload_json,'$.nativeTurnRef')='null'
                 ELSE 0 END
             AND native.provider_thread_id=:provider_thread AND native.status='active' AND native.driver='acp'
             AND native.provider_instance_id=:instance AND native.first_run_ordinal=1
             AND native.last_run_ordinal=:ordinal
             AND session.provider_session_id=:session AND session.status='ready' AND session.driver='acp'
             AND session.provider_instance_id=:instance
             AND receipt.command_type='message.dispatch' AND receipt.status='accepted'
             AND receipt.result_sequence>0 AND receipt.error IS NULL
             AND start.effect_type='provider-turn.start' AND start.status='succeeded'
             AND start.attempt_count=1 AND start.lease_owner IS NULL AND start.lease_expires_at IS NULL
             AND start.completed_at IS NOT NULL AND start.completed_at=start.updated_at AND start.last_error IS NULL
             AND CASE WHEN typeof(start.payload_json)='text'
                         AND octet_length(start.payload_json)<=4096 AND json_valid(start.payload_json)
                 THEN json_extract(start.payload_json,'$.type')='provider-turn.start'
                  AND json_extract(start.payload_json,'$.runId')=:run
                  AND (SELECT COUNT(*) FROM json_each(start.payload_json))=2
                 ELSE 0 END
             AND NOT EXISTS (
                 SELECT 1 FROM orchestration_v2_effect_outbox AS other
                 WHERE other.command_id=:command AND other.effect_type='provider-turn.start'
                   AND other.effect_id!=:effect
             )
             AND NOT EXISTS (
                 SELECT 1 FROM orchestration_v2_projection_turn_items AS item
                 WHERE item.thread_id=:thread AND item.run_id=:run AND item.provider_turn_id=:turn
                   AND item.type='run_interrupt_request'
             )
         )",
        named_params! {
            ":command": scope.command, ":project": scope.project, ":thread": scope.thread,
            ":run": scope.run, ":attempt": scope.attempt, ":root": scope.root, ":instance": scope.instance,
            ":session": scope.session, ":provider_thread": scope.provider_thread, ":turn": scope.turn,
            ":ordinal": scope.ordinal, ":effect": scope.effect, ":native_session": native_session,
        },
        |row| row.get::<_, bool>(0),
    ).map_err(|_| PreviewError::State)?;
    if found {
        Ok(())
    } else {
        Err(PreviewError::State)
    }
}
