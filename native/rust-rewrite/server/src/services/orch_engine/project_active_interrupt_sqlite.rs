//! Insert-only projection of the ordinary active-run Stop request.
//!
//! The accepted command, event, projection and interrupt effect belong to one
//! enclosing transaction. This writer does not deliver the interrupt, verify a
//! live provider process, project its result, or settle the run.

use rusqlite::{Transaction, params};
use serde_json::Value;

use crate::services::orch_engine::{
    event::StoredEvent, ids::RunAttemptId, ingest::TextBinding,
    run_fence_sqlite::require_current_running_attempt,
};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const MAX_PROJECTION_BYTES: i64 = 512 * 1024;
const MAX_REASON_BYTES: usize = 64 * 1024;

/// Requires the exact original root signal item, not a provider-origin event
/// or a terminal result. A previous request for this run cannot be replaced.
pub fn project_active_interrupt_request(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    events: &[StoredEvent],
) -> Stored<()> {
    let [row] = events else {
        return Err(refused());
    };
    let (Some(provider_thread), Some(provider_turn)) =
        (binding.provider_thread, binding.provider_turn)
    else {
        return Err(refused());
    };
    let (thread, run, node, instance, provider_thread, provider_turn, attempt_id) = (
        binding.thread.as_str(),
        binding.run.as_str(),
        binding.node.as_str(),
        binding.instance.as_str(),
        provider_thread.as_str(),
        provider_turn.as_str(),
        attempt.as_str(),
    );
    let event = &row.event;
    let base = &event.base;
    let payload = &event.payload;
    let time = base.occurred_at.as_str();
    let now = parse_time(time).ok_or_else(refused)?;
    let ordinal = payload["ordinal"]
        .as_u64()
        .filter(|n| (1..=MAX_SAFE_INTEGER).contains(n))
        .ok_or_else(refused)? as i64;

    if ![
        thread,
        run,
        node,
        instance,
        provider_thread,
        provider_turn,
        attempt_id,
        binding.driver,
        base.id.as_str(),
    ]
    .into_iter()
    .all(entity)
        || !row
            .command_id
            .as_ref()
            .is_some_and(|id| entity(id.as_str()))
        || !(1..=MAX_SAFE_INTEGER).contains(&row.sequence)
        || event.kind.as_str() != "turn-item.updated"
        || &base.thread_id != binding.thread
        || base.run_id.as_ref() != Some(binding.run)
        || base.node_id.as_ref() != Some(binding.node)
        || base.provider_instance_id.as_ref() != Some(binding.instance)
        || base.driver.is_some()
        || base.raw_event_id.is_some()
        || !payload.as_object().is_some_and(|fields| fields.len() == 16)
        || payload["threadId"] != thread
        || payload["runId"] != run
        || payload["nodeId"] != node
        || payload["providerThreadId"] != provider_thread
        || payload["providerTurnId"] != provider_turn
        || payload.get("nativeItemRef") != Some(&Value::Null)
        || payload.get("parentItemId") != Some(&Value::Null)
        || payload["type"] != "run_interrupt_request"
        || payload["status"] != "completed"
        || payload["title"] != "Interrupt requested"
        || ["startedAt", "completedAt", "updatedAt"]
            .into_iter()
            .any(|key| payload[key] != time)
        || !payload["message"].as_str().is_some_and(|reason| {
            reason.len() <= MAX_REASON_BYTES
                && !reason
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        })
    {
        return Err(refused());
    }
    let item_id = interrupt_item_id(run);
    if payload["id"] != item_id.as_str() {
        return Err(refused());
    }

    require_current_running_attempt(tx, binding.thread, binding.run, attempt)?;

    // Some provider transports do not backfill the root/attempt's turn IDs.
    // The indexed turn row and its own complete relation are authoritative
    // in either case. Refuse a conflicting non-null link, not the absence
    // of one.
    let active_since: String = tx
        .query_row(
            "SELECT t.started_at
             FROM orchestration_v2_projection_threads AS h
             JOIN orchestration_v2_projection_runs AS r ON r.thread_id=h.thread_id
             JOIN orchestration_v2_projection_run_attempts AS a
               ON a.thread_id=r.thread_id AND a.run_id=r.run_id
             JOIN orchestration_v2_projection_nodes AS n
               ON n.thread_id=r.thread_id AND n.run_id=r.run_id
             JOIN orchestration_v2_projection_provider_threads AS p ON p.thread_id=h.thread_id
             JOIN orchestration_v2_projection_provider_turns AS t ON t.thread_id=h.thread_id
             JOIN orchestration_v2_projection_provider_sessions AS s
               ON s.thread_id=h.thread_id AND s.provider_session_id=p.provider_session_id
             WHERE h.thread_id=?1 AND r.run_id=?2 AND a.attempt_id=?3 AND n.node_id=?4
               AND p.provider_thread_id=?5 AND t.provider_turn_id=?6
               AND h.archived_at IS NULL AND h.deleted_at IS NULL
               AND h.active_provider_thread_id=?5 AND h.provider_instance_id=?7
               AND r.provider_thread_id=?5 AND r.provider_instance_id=?7
               AND r.status='running' AND r.completed_at IS NULL
               AND a.provider_thread_id=?5 AND a.provider_instance_id=?7
               AND a.root_node_id=?4 AND a.status='running'
               AND (a.provider_turn_id IS NULL OR a.provider_turn_id=?6)
               AND n.root_node_id=?4 AND n.kind='root_turn' AND n.parent_node_id IS NULL
               AND n.status='running' AND n.completed_at IS NULL AND n.provider_thread_id=?5
               AND (n.provider_turn_id IS NULL OR n.provider_turn_id=?6)
               AND p.owner_node_id IS NULL AND p.provider_instance_id=?7
               AND p.driver=?8 AND p.status='active'
               AND s.provider_instance_id=?7 AND s.driver=?8 AND s.status='ready'
               AND t.provider_thread_id=?5 AND t.node_id=?4 AND t.run_attempt_id=?3
               AND t.status='running' AND t.completed_at IS NULL
               AND typeof(t.started_at)='text' AND octet_length(t.started_at)<=64
               AND CASE WHEN typeof(h.payload_json)='text' AND octet_length(h.payload_json)<=?9
                             AND json_valid(h.payload_json) THEN
                        json_extract(h.payload_json,'$.id')=?1
                    AND json_extract(h.payload_json,'$.providerInstanceId')=?7
                    AND json_extract(h.payload_json,'$.activeProviderThreadId')=?5
                    AND json_type(h.payload_json,'$.archivedAt')='null'
                    AND json_type(h.payload_json,'$.deletedAt')='null'
                   ELSE 0 END
               AND CASE WHEN typeof(r.payload_json)='text' AND octet_length(r.payload_json)<=?9
                             AND json_valid(r.payload_json) THEN
                        json_extract(r.payload_json,'$.rootNodeId')=?4
                    AND json_extract(r.payload_json,'$.providerThreadId')=?5
                    AND json_extract(r.payload_json,'$.providerInstanceId')=?7
                    AND json_type(r.payload_json,'$.completedAt')='null'
                   ELSE 0 END
               AND CASE WHEN typeof(a.payload_json)='text' AND octet_length(a.payload_json)<=?9
                             AND json_valid(a.payload_json) THEN
                        json_extract(a.payload_json,'$.id')=?3
                    AND json_extract(a.payload_json,'$.runId')=?2
                    AND json_extract(a.payload_json,'$.rootNodeId')=?4
                    AND json_extract(a.payload_json,'$.providerThreadId')=?5
                    AND json_extract(a.payload_json,'$.providerInstanceId')=?7
                    AND json_extract(a.payload_json,'$.status')='running'
                    AND ((a.provider_turn_id IS NULL AND json_type(a.payload_json,'$.providerTurnId')='null')
                      OR (a.provider_turn_id=?6 AND json_extract(a.payload_json,'$.providerTurnId')=?6))
                   ELSE 0 END
               AND CASE WHEN typeof(n.payload_json)='text' AND octet_length(n.payload_json)<=?9
                             AND json_valid(n.payload_json) THEN
                        json_extract(n.payload_json,'$.id')=?4
                    AND json_extract(n.payload_json,'$.threadId')=?1
                    AND json_extract(n.payload_json,'$.runId')=?2
                    AND json_extract(n.payload_json,'$.rootNodeId')=?4
                    AND json_extract(n.payload_json,'$.kind')='root_turn'
                    AND json_extract(n.payload_json,'$.status')='running'
                    AND json_extract(n.payload_json,'$.providerThreadId')=?5
                    AND json_type(n.payload_json,'$.parentNodeId')='null'
                    AND json_type(n.payload_json,'$.completedAt')='null'
                    AND ((n.provider_turn_id IS NULL AND json_type(n.payload_json,'$.providerTurnId')='null')
                      OR (n.provider_turn_id=?6 AND json_extract(n.payload_json,'$.providerTurnId')=?6))
                   ELSE 0 END
               AND CASE WHEN typeof(p.payload_json)='text' AND octet_length(p.payload_json)<=?9
                             AND json_valid(p.payload_json) THEN
                        json_extract(p.payload_json,'$.id')=?5
                    AND json_extract(p.payload_json,'$.appThreadId')=?1
                    AND json_extract(p.payload_json,'$.providerInstanceId')=?7
                    AND json_extract(p.payload_json,'$.driver')=?8
                    AND json_extract(p.payload_json,'$.status')='active'
                    AND json_extract(p.payload_json,'$.providerSessionId')=s.provider_session_id
                    AND json_type(p.payload_json,'$.ownerNodeId')='null'
                   ELSE 0 END
               AND CASE WHEN typeof(s.payload_json)='text' AND octet_length(s.payload_json)<=?9
                             AND json_valid(s.payload_json) THEN
                        json_extract(s.payload_json,'$.id')=s.provider_session_id
                    AND json_extract(s.payload_json,'$.providerInstanceId')=?7
                    AND json_extract(s.payload_json,'$.driver')=?8
                    AND json_extract(s.payload_json,'$.status')='ready'
                   ELSE 0 END
               AND CASE WHEN typeof(t.payload_json)='text' AND octet_length(t.payload_json)<=?9
                             AND json_valid(t.payload_json) THEN
                        json_extract(t.payload_json,'$.id')=?6
                    AND json_extract(t.payload_json,'$.providerThreadId')=?5
                    AND json_extract(t.payload_json,'$.runAttemptId')=?3
                    AND json_extract(t.payload_json,'$.nodeId')=?4
                    AND json_extract(t.payload_json,'$.status')='running'
                    AND json_extract(t.payload_json,'$.startedAt')=t.started_at
                    AND json_type(t.payload_json,'$.completedAt')='null'
                   ELSE 0 END",
            params![
                thread,
                run,
                attempt_id,
                node,
                provider_thread,
                provider_turn,
                instance,
                binding.driver,
                MAX_PROJECTION_BYTES
            ],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if parse_time(&active_since).is_none_or(|since| since > now) {
        return Err(conflict());
    }

    if tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id,thread_id,run_id,node_id,provider_thread_id,provider_turn_id,
             parent_item_id,ordinal,type,status,updated_at,payload_json,inline_work_output)
         SELECT ?1,?2,?3,?4,?5,?6,NULL,?7,'run_interrupt_request','completed',?8,?9,0
         WHERE NOT EXISTS (
             SELECT 1 FROM orchestration_v2_projection_turn_items
             WHERE turn_item_id=?1
                OR (thread_id=?2 AND ordinal>=?7)
                OR (thread_id=?2 AND run_id=?3 AND type='run_interrupt_request')
         ) AND NOT EXISTS (
             SELECT 1 FROM orchestration_v2_turn_item_positions
             WHERE thread_id=?2 AND ((turn_item_id<>?1 AND ordinal>=?7)
                                  OR (turn_item_id=?1 AND ordinal<>?7))
         )",
        params![
            item_id,
            thread,
            run,
            node,
            provider_thread,
            provider_turn,
            ordinal,
            time,
            payload.to_string()
        ],
    )? != 1
    {
        return Err(conflict());
    }
    Ok(())
}

fn interrupt_item_id(run: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::from("turn-item:run:");
    for byte in run.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            write!(&mut encoded, "%{byte:02X}").expect("writing to String cannot fail");
        }
    }
    encoded.push_str(":signal:interrupt-request");
    encoded
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn parse_time(value: &str) -> Option<jiff::Timestamp> {
    if value.len() > 64 || !value.ends_with('Z') {
        return None;
    }
    let time: jiff::Timestamp = value.parse().ok()?;
    (time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == value).then_some(time)
}

fn refused() -> StoreError {
    StoreError("unsupported active interrupt request projection".into())
}

fn conflict() -> StoreError {
    StoreError("active interrupt request projection conflict".into())
}
