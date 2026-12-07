//! Generated-only disposition for an exact predecessor checkpoint.
//! No checkpoint is captured and normal outbox ordering is not bypassed.

use rusqlite::{Transaction, params};
use serde_json::json;
use uuid::{Uuid, Variant, Version};

use super::super::orchestration::db::{StoreError, Stored};
use super::{
    command::ServerCommand,
    continuation_proof_sqlite::{ContinuationProof, PreviewIdentity, prove_preview_continuation},
    continuation_sqlite::ContinuationRequest,
    effect::EffectRequest,
    ids::EffectId,
};

pub(super) const CANCELLED_FIXTURE_CHECKPOINT_REASON: &str =
    "Skipped: generated preview never captures workspace checkpoints.";

pub(super) fn cancel_fixture_checkpoint_in(
    tx: &Transaction<'_>,
    request: &ContinuationRequest<'_>,
    predecessor: &ContinuationProof,
    successor: &ServerCommand,
    identity: PreviewIdentity,
) -> Stored<EffectId> {
    let thread = request.thread;
    let project = request.project.as_str();
    let instance = request.target.instance;
    let provider_thread = request.target.provider_thread;
    let at = request.accepted_at;
    let thread_str = thread.as_str();
    let run = predecessor.prior_run_id.as_str();
    let prior = fixture_suffix(run, "run", thread_str).ok_or_else(refused)?;
    let following =
        fixture_suffix(successor.command_id().as_str(), "send", thread_str).ok_or_else(refused)?;
    let now = at
        .as_str()
        .parse::<jiff::Timestamp>()
        .map_err(|_| refused())?;
    if !at.as_str().ends_with('Z')
        || predecessor.prior_ordinal != 1
        || prior == following
        || successor.type_tag() != "message.dispatch"
        || successor.thread_id() != thread
        || &prove_preview_continuation(tx, project, thread, instance, provider_thread, identity)?
            != predecessor
    {
        return Err(refused());
    }

    // The callback of commit_single_thread has staged the exact successor's
    // receipt and event batch, but not its projections or Start. Refuse a
    // direct caller outside that atomic admission boundary.
    let prior_send = format!("fixture-project:send:{thread_str}:{prior}");
    let following_run = format!("fixture-project:run:{thread_str}:{following}");
    let (prior_committed, successor_staged): (bool, bool) = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_command_receipts WHERE command_id=?1
              AND aggregate_kind='thread' AND aggregate_id=?3 AND command_type='message.dispatch'
              AND status='accepted' AND error IS NULL AND result_sequence>0
              AND EXISTS(SELECT 1 FROM orchestration_events WHERE command_id=?1
                    AND aggregate_kind='thread' AND stream_id=?3 AND application_event_version=2
                    AND event_type='run.created'
                    AND CASE WHEN json_valid(payload_json) AND octet_length(payload_json)<=16384
                         THEN json_extract(payload_json,'$.id')=?5 ELSE 0 END)
         ), EXISTS(
            SELECT 1 FROM orchestration_command_receipts WHERE command_id=?2
              AND aggregate_kind='thread' AND aggregate_id=?3 AND command_type='message.dispatch'
              AND status='accepted' AND error IS NULL AND result_sequence=0 AND accepted_at=?4
              AND (SELECT COUNT(*) FROM orchestration_events WHERE command_id=?2
                    AND aggregate_kind='thread' AND stream_id=?3
                    AND application_event_version=2 AND occurred_at=?4)=7
              AND EXISTS(SELECT 1 FROM orchestration_events WHERE command_id=?2
                    AND aggregate_kind='thread' AND stream_id=?3 AND application_event_version=2
                    AND event_type='run.created' AND occurred_at=?4
                    AND CASE WHEN json_valid(payload_json) AND octet_length(payload_json)<=16384
                         THEN json_extract(payload_json,'$.id')=?6
                              AND json_extract(payload_json,'$.ordinal')=2 ELSE 0 END)
         )",
        params![
            prior_send,
            successor.command_id().as_str(),
            thread_str,
            at.as_str(),
            run,
            following_run,
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !prior_committed || !successor_staged {
        return Err(refused());
    }

    // There must be just this one earlier pending effect. Other pending or
    // claimed effects must not be skipped, even if their payload is valid.
    let effect = format!("effect:checkpoint.capture:{run}");
    let checkpoint_command = format!("command:{effect}");
    let scope = format!("fixture-project:checkpoint:{thread_str}:{prior}");
    let count: u64 = tx.query_row(
        "SELECT COUNT(*) FROM (
           SELECT 1 FROM orchestration_v2_effect_outbox
           WHERE thread_id=?1 AND status IN ('pending','running') LIMIT 2
         )",
        [thread_str],
        |row| row.get(0),
    )?;
    if count != 1 {
        return Err(refused());
    }
    let (raw, created_at): (String, String) = tx
        .query_row(
            "SELECT payload_json,created_at FROM orchestration_v2_effect_outbox
             WHERE thread_id=?1 AND effect_id=?2 AND command_id=?3 AND effect_type='checkpoint.capture'
               AND status='pending' AND attempt_count=0 AND lease_owner IS NULL AND lease_expires_at IS NULL
               AND completed_at IS NULL AND last_error IS NULL AND created_at=updated_at
               AND available_at=created_at
               AND octet_length(payload_json)<=4096",
            params![thread_str, effect, checkpoint_command],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| refused())?;
    let expected = EffectRequest::decode(&json!({
        "type":"checkpoint.capture","runId":run,"scopeId":scope
    }))
    .map_err(|_| refused())?;
    let canonical = expected.to_wire().to_string();
    if raw != canonical
        || created_at
            .parse::<jiff::Timestamp>()
            .map_err(|_| refused())?
            > now
    {
        return Err(refused());
    }
    let stamped = now.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let changed = tx.execute(
        "UPDATE orchestration_v2_effect_outbox
         SET status='cancelled',completed_at=?4,updated_at=?4,last_error=?5
         WHERE thread_id=?1 AND effect_id=?2 AND command_id=?3 AND effect_type='checkpoint.capture'
           AND status='pending' AND attempt_count=0 AND lease_owner IS NULL AND lease_expires_at IS NULL
           AND completed_at IS NULL AND last_error IS NULL AND created_at=?6 AND updated_at=?6
           AND available_at=?6
           AND payload_json=?7",
        params![thread_str, effect, checkpoint_command, stamped, CANCELLED_FIXTURE_CHECKPOINT_REASON, created_at, canonical],
    )?;
    if changed != 1 {
        return Err(refused());
    }
    Ok(EffectId::new(effect))
}

fn fixture_suffix<'a>(id: &'a str, kind: &str, thread: &str) -> Option<&'a str> {
    let suffix = id.strip_prefix(&format!("fixture-project:{kind}:{thread}:"))?;
    let uuid = Uuid::try_parse(suffix).ok()?;
    (uuid.get_version() == Some(Version::Random)
        && uuid.get_variant() == Variant::RFC4122
        && uuid.to_string() == suffix)
        .then_some(suffix)
}

fn refused() -> StoreError {
    StoreError("generated predecessor checkpoint cannot be skipped".into())
}
