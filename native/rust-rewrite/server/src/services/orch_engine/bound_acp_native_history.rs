//! Native read projection for one previously admitted bound ACP first Send.
//! This is not a history enumerator, authorization check, or transport call.

use rusqlite::{Transaction, params};
use serde::Serialize;

use crate::services::orchestration::db::{Store, StoreError, Stored};

use super::{
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    first_send::FirstSendIds,
    first_send_sqlite::{FirstSendOutcome, FirstSendRequest, read_scoped_first_send_outcome},
    ids::{CommandId, MessageId, ProjectId, ThreadId},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
};

/// Authorized app-facing selector, obtained separately from command decode.
/// The full original intake and captured route are additional requirements.
pub struct BoundAcpNativeHistoryScope<'a> {
    pub project: &'a ProjectId,
    pub thread: &'a ThreadId,
    pub command: &'a CommandId,
}

/// This is not synthetic ChatTurn: a real route must not invent fixture
/// model/profile choices or populate the synthetic chat's history table.
#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundAcpNativeTurn {
    pub ordinal: u64,
    pub command_id: CommandId,
    pub text: String,
    pub reply: String,
    pub completed_at: String,
}

#[derive(Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "turn", rename_all = "camelCase")]
pub enum BoundAcpNativeHistory {
    Absent,
    /// Durable intake without a final result. Does not imply a live owner.
    Pending,
    Interrupted,
    Completed(BoundAcpNativeTurn),
}

impl std::fmt::Debug for BoundAcpNativeHistory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Absent => "Absent",
            Self::Pending => "Pending",
            Self::Interrupted => "Interrupted",
            Self::Completed(_) => "Completed",
        })
    }
}

/// Return at most one final authored pair for this exact command. The reused
/// receipt-aware reader proves the admitted prompt and the root/attempt/node
/// terminal before supplying text. Repeated reads return the same command
/// and ordinal without appending any history, and a different scope fails.
pub fn read_bound_acp_native_history(
    store: &Store,
    scope: BoundAcpNativeHistoryScope<'_>,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<BoundAcpNativeHistory> {
    // Keep the public wire types unchanged; only internal callers can
    // request authored IDs tied to their own already-open read snapshot.
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| conflict())?;
    let (history, _) =
        read_bound_acp_native_history_in(store, &tx, scope, binding, command, request)?;
    tx.commit().map_err(|_| conflict())?;
    Ok(history)
}

pub(super) type BoundAcpNativeRead = (BoundAcpNativeHistory, Option<(MessageId, MessageId)>);

pub(super) fn read_bound_acp_native_history_in(
    store: &Store,
    tx: &Transaction<'_>,
    scope: BoundAcpNativeHistoryScope<'_>,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<BoundAcpNativeRead> {
    let ids = request.target;
    if !std::ptr::eq::<rusqlite::Connection>(&**tx, store.connection())
        || scope.project != binding.project()
        || scope.thread != binding.thread()
        || scope.thread != request.thread
        || scope.thread != command.thread_id()
        || scope.command != command.command_id()
        || ids.instance != binding.instance()
        || ids.provider_thread != binding.provider_thread()
        || request.provider_template != binding.idle()
    {
        return Err(conflict());
    }
    let dispatch = bind_ordinary_text_dispatch(command, scope.thread, request.message)
        .map_err(|_| conflict())?;
    // The receipt-aware outcome reader joins this exact SQLite snapshot
    // rather than starting a second read. No independent commit is allowed.
    let project_active: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM projection_projects
          WHERE project_id=?1 AND archived_at IS NULL AND deleted_at IS NULL)",
            [scope.project.as_str()],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if !project_active {
        return Err(conflict());
    }
    let mut authored = None;
    let history = match read_scoped_first_send_outcome(store, scope.project, command, request)
        .map_err(|_| conflict())?
    {
        None => BoundAcpNativeHistory::Absent,
        Some(FirstSendOutcome::Pending) => BoundAcpNativeHistory::Pending,
        Some(FirstSendOutcome::Interrupted) => BoundAcpNativeHistory::Interrupted,
        Some(FirstSendOutcome::Completed {
            reply,
            completed_at,
        }) => {
            authored = Some(require_completed_wire_pair(
                tx,
                binding,
                ids,
                dispatch.message_id(),
                &completed_at,
            )?);
            BoundAcpNativeHistory::Completed(BoundAcpNativeTurn {
                ordinal: 1,
                command_id: scope.command.clone(),
                // The outcome reader requires exact equality with the
                // stored author's text and creation source before success.
                text: dispatch.text().to_owned(),
                reply,
                completed_at,
            })
        }
    };
    Ok((history, authored))
}

/// Further narrow the generic outcome's assistant to the exact completed
/// first wire turn on this captured native session. No provider record or
/// opaque SQL payload leaves this query.
fn require_completed_wire_pair(
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    ids: FirstSendIds<'_>,
    user_message: &MessageId,
    completed_at: &str,
) -> Stored<(MessageId, MessageId)> {
    let turn = format!("acp-text-turn:{}:1", ids.attempt);
    let reply = format!("acp-text-reply:{turn}");
    let (stored_user, stored_reply): (String, String) = tx.query_row(
        "SELECT author.message_id,reply.message_id FROM orchestration_v2_projection_provider_turns AS turn
             JOIN orchestration_v2_projection_provider_threads AS peer
               ON peer.provider_thread_id=turn.provider_thread_id AND peer.thread_id=turn.thread_id
             JOIN orchestration_v2_projection_messages AS reply
               ON reply.thread_id=turn.thread_id AND reply.node_id=turn.node_id
             JOIN orchestration_v2_projection_messages AS author
               ON author.thread_id=turn.thread_id AND author.node_id=turn.node_id AND author.run_id=?10
             JOIN orchestration_v2_projection_checkpoint_scopes AS ck
               ON ck.thread_id=turn.thread_id AND ck.node_id=turn.node_id
             WHERE turn.provider_turn_id=?1 AND turn.thread_id=?2 AND turn.provider_thread_id=?3
               AND turn.node_id=?4 AND turn.run_attempt_id=?5 AND turn.ordinal=1
               AND turn.status='completed' AND turn.completed_at=?6
               AND peer.provider_session_id=?7 AND peer.provider_instance_id=?8 AND peer.driver='acp'
               AND reply.message_id=?9 AND reply.role='assistant' AND reply.streaming=0 AND reply.run_id=?10
               AND author.message_id=?14 AND author.role='user' AND author.streaming=0
               AND ck.scope_id=?11 AND ck.run_id=?10 AND ck.provider_thread_id=?3
               AND CASE WHEN typeof(turn.payload_json)='text' AND octet_length(turn.payload_json)<=131072
                           AND json_valid(turn.payload_json) THEN
                    json_extract(turn.payload_json,'$.nativeThreadRef.nativeId')=?12
                    AND json_extract(turn.payload_json,'$.nativeThreadRef.driver')='acp'
                    AND json_extract(turn.payload_json,'$.nativeThreadRef.strength')='strong'
                    AND json_type(turn.payload_json,'$.nativeTurnRef')='null'
                    AND json_extract(turn.payload_json,'$.completedAt')=?6
                   ELSE 0 END
               AND CASE WHEN typeof(ck.payload_json)='text' AND octet_length(ck.payload_json)<=131072
                           AND json_valid(ck.payload_json)
                   THEN json_extract(ck.payload_json,'$.cwd')=?13 ELSE 0 END",
        params![
            turn,
            binding.thread().as_str(),
            binding.provider_thread().as_str(),
            ids.root.as_str(),
            ids.attempt.as_str(),
            completed_at,
            binding.session().as_str(),
            binding.instance().as_str(),
            reply,
            ids.run.as_str(),
            ids.checkpoint_scope.as_str(),
            binding.native_session(),
            binding.cwd(),
            user_message.as_str(),
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(|_| conflict())?;
    if stored_user == stored_reply {
        return Err(conflict());
    }
    // Return actual stored IDs; the canonical reply formula above is only
    // an identity predicate, not a source of response fields.
    Ok((MessageId::new(stored_user), MessageId::new(stored_reply)))
}

fn conflict() -> StoreError {
    StoreError("bound ACP native history scope conflict".into())
}

#[cfg(test)]
mod tests {
    use serde_json::{json, to_value};

    use super::*;

    #[test]
    fn native_receipt_withholds_nonterminal_text_and_never_claims_fixture_choices() {
        for (receipt, status) in [
            (BoundAcpNativeHistory::Absent, "absent"),
            (BoundAcpNativeHistory::Pending, "pending"),
            (BoundAcpNativeHistory::Interrupted, "interrupted"),
        ] {
            assert_eq!(to_value(receipt).unwrap(), json!({"status": status}));
        }

        let receipt = BoundAcpNativeHistory::Completed(BoundAcpNativeTurn {
            ordinal: 1,
            command_id: CommandId::new("command"),
            text: "authored".into(),
            reply: "recorded".into(),
            completed_at: "2026-12-07T20:00:00.000Z".into(),
        });
        assert_eq!(format!("{receipt:?}"), "Completed");
        assert_eq!(
            to_value(receipt).unwrap(),
            json!({
                "status":"completed",
                "turn": {
                    "ordinal":1, "commandId":"command", "text":"authored", "reply":"recorded",
                    "completedAt":"2026-12-07T20:00:00.000Z",
                }
            })
        );
    }
}
