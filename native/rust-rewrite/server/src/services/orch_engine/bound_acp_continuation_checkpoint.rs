//! Dispose of one exact predecessor checkpoint in the private owned,
//! non-retained second Send transaction. Never opens the workspace.

use rusqlite::{Transaction, params};
use serde_json::{Map, Value, json};

use crate::services::orchestration::db::{StoreError, Stored};

use super::{
    bound_acp_owned_store::is_retained_bound_acp_thread,
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    effect::EffectRequest,
    event::StoredEvent,
    ids::{CheckpointScopeId, CommandId, EffectId, MessageId, NodeId, RunAttemptId, RunId},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
};

pub(super) const CANCELLED_BOUND_ACP_CHECKPOINT_REASON: &str =
    "Skipped: private bound ACP continuation never captures workspace checkpoints.";

const TAGS: [&str; 7] = [
    "provider-thread.updated",
    "run.created",
    "run-attempt.created",
    "node.updated",
    "checkpoint-scope.created",
    "message.updated",
    "turn-item.updated",
];

pub(super) struct BoundAcpCheckpointPredecessor<'a> {
    pub(super) command: &'a CommandId,
    pub(super) run: &'a RunId,
    pub(super) attempt: &'a RunAttemptId,
    pub(super) root: &'a NodeId,
    pub(super) checkpoint: &'a CheckpointScopeId,
}

/// Must run in the callback with the successor's receipt and seven events
/// staged, before projecting it or enqueuing its Start. Propagate failures
/// to roll back all of that transaction's writes.
pub(super) fn cancel_bound_acp_predecessor_checkpoint_in(
    tx: &Transaction<'_>,
    bound: &BoundAcpStart,
    prior: BoundAcpCheckpointPredecessor<'_>,
    successor: &ServerCommand,
    staged: &[StoredEvent],
) -> Stored<EffectId> {
    if is_retained_bound_acp_thread(tx, bound.project(), bound.thread(), bound.instance())?
        || successor.command_id() == prior.command
    {
        return Err(refused());
    }
    let completion = prove_completed_predecessor(tx, bound, &prior)?;
    let accepted_at = prove_staged_successor(tx, bound, &prior, successor, staged)?;
    if parse_time(&completion)? > parse_time(accepted_at)? {
        return Err(refused());
    }

    let thread = bound.thread().as_str();
    let effect = format!("effect:checkpoint.capture:{}", prior.run);
    let command = format!("command:{effect}");
    let expected = EffectRequest::decode(&json!({
        "type":"checkpoint.capture", "runId":prior.run, "scopeId":prior.checkpoint,
    }))
    .map_err(|_| refused())?
    .to_wire()
    .to_string();
    let sole: bool = tx.query_row(
        "SELECT COUNT(*)=1 FROM (
            SELECT 1 FROM orchestration_v2_effect_outbox
            WHERE thread_id=?1 AND status IN ('pending','running') LIMIT 2
         )",
        [thread],
        |row| row.get(0),
    )?;
    if !sole {
        return Err(refused());
    }
    // Exact state, identity and byte-canonical payload all participate in
    // the row-specific write. Do not touch or scan other threads' work.
    if tx.execute(
        "UPDATE orchestration_v2_effect_outbox
         SET status='cancelled',completed_at=?4,updated_at=?4,last_error=?5
         WHERE thread_id=?1 AND effect_id=?2 AND command_id=?3 AND effect_type='checkpoint.capture'
           AND status='pending' AND attempt_count=0 AND lease_owner IS NULL AND lease_expires_at IS NULL
           AND completed_at IS NULL AND last_error IS NULL AND created_at=?6 AND updated_at=?6
           AND available_at=?6 AND typeof(payload_json)='text' AND payload_json=?7",
        params![thread, effect, command, accepted_at, CANCELLED_BOUND_ACP_CHECKPOINT_REASON, completion, expected],
    )? != 1 {
        return Err(refused());
    }
    Ok(EffectId::new(effect))
}

fn prove_completed_predecessor(
    tx: &Transaction<'_>,
    bound: &BoundAcpStart,
    prior: &BoundAcpCheckpointPredecessor<'_>,
) -> Stored<String> {
    tx.query_row(
        "SELECT r.completed_at
         FROM projection_projects AS p
         JOIN orchestration_v2_projection_threads AS t ON t.project_id=p.project_id
         JOIN orchestration_v2_projection_runs AS r ON r.thread_id=t.thread_id
         JOIN orchestration_v2_projection_run_attempts AS a ON a.thread_id=t.thread_id AND a.run_id=r.run_id
         JOIN orchestration_v2_projection_nodes AS n ON n.thread_id=t.thread_id AND n.run_id=r.run_id
         JOIN orchestration_v2_projection_checkpoint_scopes AS c
           ON c.thread_id=t.thread_id AND c.run_id=r.run_id AND c.node_id=n.node_id
         JOIN orchestration_command_receipts AS receipt ON receipt.aggregate_id=t.thread_id
         WHERE p.project_id=?1 AND p.archived_at IS NULL AND p.deleted_at IS NULL
           AND t.thread_id=?2 AND t.archived_at IS NULL AND t.deleted_at IS NULL
           AND t.provider_instance_id=?3 AND t.active_provider_thread_id=?4
           AND r.run_id=?5 AND r.ordinal=1 AND r.status='completed'
           AND r.provider_thread_id=?4 AND r.provider_instance_id=?3 AND r.completed_at IS NOT NULL
           AND a.attempt_id=?6 AND a.attempt_ordinal=1 AND a.status='completed'
           AND a.root_node_id=?7 AND a.provider_instance_id=?3 AND a.provider_thread_id=?4
           AND n.node_id=?7 AND n.root_node_id=?7 AND n.kind='root_turn' AND n.status='completed'
           AND n.parent_node_id IS NULL AND n.provider_thread_id=?4 AND n.checkpoint_scope_id=?8
           AND n.completed_at=r.completed_at
           AND c.scope_id=?8 AND c.provider_thread_id=?4 AND c.kind='root_run'
           AND c.parent_scope_id IS NULL AND c.ordinal_within_parent=0 AND c.advances_app_run_count=1
           AND receipt.command_id=?9 AND receipt.aggregate_kind='thread'
           AND receipt.command_type='message.dispatch' AND receipt.status='accepted'
           AND receipt.error IS NULL AND receipt.result_sequence>0
           AND receipt.accepted_at=r.requested_at AND c.created_at=r.requested_at
           AND CASE WHEN json_valid(r.payload_json) AND octet_length(r.payload_json)<=65536 THEN
             json_extract(r.payload_json,'$.activeAttemptId')=?6
             AND json_extract(r.payload_json,'$.rootNodeId')=?7
             AND json_type(r.payload_json,'$.checkpointId')='null'
             AND json_extract(r.payload_json,'$.completedAt')=r.completed_at
           ELSE 0 END
           AND CASE WHEN json_valid(c.payload_json) AND octet_length(c.payload_json)<=65536 THEN
             json_extract(c.payload_json,'$.id')=?8 AND json_extract(c.payload_json,'$.threadId')=?2
             AND json_extract(c.payload_json,'$.runId')=?5 AND json_extract(c.payload_json,'$.nodeId')=?7
             AND json_extract(c.payload_json,'$.providerThreadId')=?4 AND json_extract(c.payload_json,'$.cwd')=?10
             AND NOT EXISTS(SELECT 1 FROM json_each(c.payload_json) GROUP BY key HAVING COUNT(*)>1)
           ELSE 0 END
           AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_checkpoints
                          WHERE thread_id=?2 AND (scope_id=?8 OR run_id=?5))
           AND (SELECT COUNT(*) FROM (
                    SELECT 1 FROM orchestration_events WHERE command_id=?9 LIMIT 8
               ))=7
           AND (SELECT COUNT(*) FROM orchestration_events WHERE command_id=?9
                    AND aggregate_kind='thread' AND stream_id=?2 AND application_event_version=2
                    AND occurred_at=receipt.accepted_at)=7
           AND EXISTS(SELECT 1 FROM orchestration_events WHERE command_id=?9 AND event_type='turn-item.updated'
                      AND sequence=receipt.result_sequence)
           AND EXISTS(SELECT 1 FROM orchestration_events WHERE command_id=?9 AND event_type='run.created'
                      AND CASE WHEN json_valid(payload_json) AND octet_length(payload_json)<=65536 THEN
                         json_extract(payload_json,'$.id')=?5 AND json_extract(payload_json,'$.ordinal')=1
                         AND json_extract(payload_json,'$.activeAttemptId')=?6
                         AND json_extract(payload_json,'$.rootNodeId')=?7
                      ELSE 0 END)
           AND EXISTS(SELECT 1 FROM orchestration_events WHERE command_id=?9
                      AND event_type='checkpoint-scope.created' AND payload_json=c.payload_json)",
        params![
            bound.project().as_str(),bound.thread().as_str(),bound.instance().as_str(),
            bound.provider_thread().as_str(),prior.run.as_str(),prior.attempt.as_str(),prior.root.as_str(),
            prior.checkpoint.as_str(),prior.command.as_str(),bound.cwd(),
        ],
        |row| row.get(0),
    ).map_err(|_| refused())
}

fn prove_staged_successor<'a>(
    tx: &Transaction<'_>,
    bound: &BoundAcpStart,
    prior: &BoundAcpCheckpointPredecessor<'_>,
    successor: &ServerCommand,
    staged: &'a [StoredEvent],
) -> Stored<&'a str> {
    let [provider, run, attempt, root, scope, message, item] = staged else {
        return Err(refused());
    };
    let run_id = id(&run.event.payload, "id")?;
    let attempt_id = id(&attempt.event.payload, "id")?;
    let root_id = id(&root.event.payload, "id")?;
    let scope_id = id(&scope.event.payload, "id")?;
    let message_id = MessageId::new(id(&message.event.payload, "id")?);
    let dispatch = bind_ordinary_text_dispatch(successor, bound.thread(), &message_id)
        .map_err(|_| refused())?;
    let time = run.event.base.occurred_at.as_str();
    if run_id == prior.run.as_str()
        || attempt_id == prior.attempt.as_str()
        || root_id == prior.root.as_str()
        || scope_id == prior.checkpoint.as_str()
        || run.event.payload["ordinal"] != 2
        || run.event.payload["status"] != "starting"
        || run.event.payload["rootNodeId"] != root_id
        || run.event.payload["activeAttemptId"] != attempt_id
        || run.event.payload["userMessageId"] != message_id.as_str()
        || provider.event.payload["id"] != bound.provider_thread().as_str()
        || provider.event.payload["providerSessionId"] != bound.session().as_str()
        || provider.event.payload["lastRunOrdinal"] != 2
        || scope.event.payload["cwd"] != bound.cwd()
        || scope.event.payload["providerThreadId"] != bound.provider_thread().as_str()
        || root.event.payload["checkpointScopeId"] != scope_id
        || message.event.payload["text"] != dispatch.text()
        || message.event.payload["creationSource"] != dispatch.source().as_str()
        || message.event.payload["createdBy"] != "user"
        || item.event.payload["messageId"] != message_id.as_str()
        || item.event.payload["text"] != dispatch.text()
        || staged
            .windows(2)
            .any(|rows| rows[0].sequence >= rows[1].sequence)
    {
        return Err(refused());
    }
    let staged_receipt: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_command_receipts
              WHERE command_id=?1 AND aggregate_kind='thread' AND aggregate_id=?2
                AND command_type='message.dispatch' AND status='accepted' AND error IS NULL
                AND result_sequence=0 AND accepted_at=?3)
            AND (SELECT COUNT(*) FROM (
               SELECT 1 FROM orchestration_events WHERE command_id=?1 LIMIT 8
            ))=7
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE run_id=?4 OR (thread_id=?2 AND ordinal=2))
            AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE command_id=?1
                          OR effect_id='effect:'||?1||':provider-turn.start:'||?4)",
        params![successor.command_id().as_str(), bound.thread().as_str(), time, run_id],
        |row| row.get(0),
    )?;
    if !staged_receipt {
        return Err(refused());
    }
    for (index, (row, tag)) in staged.iter().zip(TAGS).enumerate() {
        let event = &row.event;
        let base = &event.base;
        if row.command_id.as_ref() != Some(successor.command_id())
            || event.kind.as_str() != tag
            || event.thread_id() != bound.thread()
            || base.occurred_at.as_str() != time
            || base.raw_event_id.is_some()
            || base.provider_instance_id.as_ref() != Some(bound.instance())
            || base.driver.as_deref() != (index == 0).then_some("acp")
            || base.run_id.as_ref().map(RunId::as_str) != (index != 0).then_some(run_id)
            || base.node_id.as_ref().map(NodeId::as_str) != (index != 0).then_some(root_id)
            || !(1..=9_007_199_254_740_991).contains(&row.sequence)
        {
            return Err(refused());
        }
        let metadata: Map<String, Value> = [
            ("providerInstanceId", Some(bound.instance().as_str())),
            ("driver", base.driver.as_deref()),
            ("runId", base.run_id.as_ref().map(RunId::as_str)),
            ("nodeId", base.node_id.as_ref().map(NodeId::as_str)),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|v| (key.to_owned(), Value::from(v))))
        .collect();
        let matches: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_events WHERE sequence=?1 AND event_id=?2
               AND command_id=?3 AND aggregate_kind='thread' AND stream_id=?4 AND event_type=?5
               AND application_event_version=2 AND occurred_at=?6 AND actor_kind='server'
               AND payload_json=?7 AND metadata_json=?8)",
            params![
                row.sequence,
                base.id.as_str(),
                successor.command_id().as_str(),
                bound.thread().as_str(),
                tag,
                time,
                event.payload.to_string(),
                Value::Object(metadata).to_string()
            ],
            |row| row.get(0),
        )?;
        if !matches {
            return Err(refused());
        }
    }
    Ok(time)
}

fn id<'a>(row: &'a Value, key: &str) -> Stored<&'a str> {
    row[key]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 4096
                && id.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == *id
                && !id.chars().any(char::is_control)
        })
        .ok_or_else(refused)
}

fn parse_time(text: &str) -> Stored<jiff::Timestamp> {
    let parsed = text.parse::<jiff::Timestamp>().map_err(|_| refused())?;
    if parsed.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() != text {
        return Err(refused());
    }
    Ok(parsed)
}

fn refused() -> StoreError {
    StoreError("bound ACP predecessor checkpoint cannot be skipped".into())
}
