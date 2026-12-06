//! Shell reconnect admission on one caller-owned SQLite read snapshot.
//! This measures source rows only. It neither decodes events nor starts a stream.

use rusqlite::{OptionalExtension, Transaction, params};

use super::errors::StoreError;
use super::subscribe_shell::{ShellResumePlan, ShellResumeStart, start_resume};

const MAX_WIRE_SEQUENCE: u64 = 9_007_199_254_740_991;
const APPLICATION_SCOPE: &str =
    "(aggregate_kind = 'project' OR (application_event_version = 2 AND aggregate_kind = 'thread'))";

// OrchestrationEventStore.ts's restoredPayloadJson at baseline 02d72755.
// bytes count the expanded prompt, including references to anchors outside the window.
const RESTORED_PAYLOAD: &str = "CASE
    WHEN orchestration_events.event_type IN ('subagent.updated', 'turn-item.updated')
      AND json_type(orchestration_events.payload_json, '$.promptSequence') = 'integer'
    THEN json_set(
      json_remove(orchestration_events.payload_json, '$.promptSequence'),
      '$.prompt',
      (SELECT json_extract(anchor.payload_json, '$.prompt')
       FROM orchestration_events AS anchor
       WHERE anchor.sequence = json_extract(orchestration_events.payload_json, '$.promptSequence'))
    )
    ELSE orchestration_events.payload_json
  END";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellSourceEvidence {
    pub event_count: u64,
    pub restored_payload_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellReplayRead {
    pub application_head: u64,
    pub plan: ShellResumePlan,
    /// No stats read for an empty or preliminarily rejected range.
    /// Present only for a nonempty, admitted replay.
    pub evidence: Option<ShellSourceEvidence>,
}

fn read_error() -> StoreError {
    StoreError("invalid shell replay source evidence".into())
}

fn safe_sequence(value: i64) -> Result<u64, StoreError> {
    u64::try_from(value)
        .ok()
        .filter(|v| *v <= MAX_WIRE_SEQUENCE)
        .ok_or_else(read_error)
}

/// Read the exact application head, pruning boundary, and admitted range on
/// the same SQLite snapshot. A future streamer using another snapshot must
/// recheck pruning after its own read; this seam makes no such read.
pub fn read_shell_replay(
    tx: &Transaction<'_>,
    after_sequence: Option<u64>,
    http_snapshot_fallback: bool,
) -> Result<ShellReplayRead, StoreError> {
    let head: Option<i64> = tx
        .query_row(
            &format!(
                "SELECT MAX(sequence) FROM orchestration_events
             INDEXED BY idx_orchestration_events_application_high_water
             WHERE {APPLICATION_SCOPE}"
            ),
            [],
            |row| row.get(0),
        )
        .map_err(|_| read_error())?;
    let application_head = safe_sequence(head.unwrap_or(0))?;
    if head.is_some() && application_head == 0 {
        return Err(read_error());
    }

    let result = |plan, evidence| ShellReplayRead {
        application_head,
        plan,
        evidence,
    };

    // Reject future/excess-gap cursors, or resolve fresh/at-head immediately
    // without reading the watermark, just as canResumeShellFrom does.
    if let ShellResumeStart::Ready(plan) =
        start_resume(after_sequence, application_head, 0, http_snapshot_fallback)
    {
        return Ok(result(plan, None));
    }
    let pruned: Option<i64> = tx
        .query_row(
            "SELECT last_sequence FROM orchestration_v2_projection_metadata
             WHERE projection_name = 'event-log-pruned-through'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| read_error())?;
    let pruned_through = safe_sequence(pruned.unwrap_or(0))?;
    let window = match start_resume(
        after_sequence,
        application_head,
        pruned_through,
        http_snapshot_fallback,
    ) {
        ShellResumeStart::Ready(plan) => return Ok(result(plan, None)),
        ShellResumeStart::CheckReplay(window) => window,
    };

    let (after, through) = window.bounds();
    let (count, through_evidence, sized_count, bytes): (i64, Option<i64>, i64, i64) = tx
        .query_row(
            &format!(
                "SELECT COUNT(*), MAX(sequence), COUNT(bytes), COALESCE(SUM(bytes), 0)
             FROM (
               SELECT sequence,
                 CASE WHEN typeof(payload_json) = 'text'
                   THEN octet_length({RESTORED_PAYLOAD}) END AS bytes
               FROM orchestration_events
               INDEXED BY idx_orchestration_events_application_high_water
               WHERE sequence > ?1 AND sequence <= ?2 AND {APPLICATION_SCOPE}
             )"
            ),
            params![after as i64, through as i64],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|_| read_error())?;

    // Global sequence gaps can be legitimate (e.g. v1 thread rows). The upper
    // endpoint must nevertheless be a qualified row on this same snapshot.
    let count = u64::try_from(count).map_err(|_| read_error())?;
    let bytes = u64::try_from(bytes).map_err(|_| read_error())?;
    if count == 0
        || count > through - after
        || u64::try_from(sized_count).ok() != Some(count)
        || through_evidence != Some(through as i64)
    {
        return Err(read_error());
    }
    match window.admit_stored(bytes) {
        Ok(admitted) => Ok(result(
            admitted.finish(pruned_through),
            Some(ShellSourceEvidence {
                event_count: count,
                restored_payload_bytes: bytes,
            }),
        )),
        Err(plan) => Ok(result(plan, None)),
    }
}
