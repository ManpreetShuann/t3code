//! Passive same-snapshot delivery fence for the ordinary ACP interrupt fixture.
//! Callers own execution, lease renewal/settlement and revalidation after
//! leaving this transaction; this check never reserves or calls anything.

use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;

use super::super::orchestration::db::{StoreError, Stored};
use super::{
    ids::{EffectId, ProviderSessionId, RunAttemptId},
    ingest::TextBinding,
    run_fence_sqlite::require_current_running_attempt,
};

const MAX_REQUEST_BYTES: i64 = 80 * 1024;
const MAX_RECORD_BYTES: i64 = 512 * 1024;

pub struct InterruptDeliveryClaim<'a> {
    pub effect: &'a EffectId,
    pub worker_id: &'a str,
    /// Exact generation returned by outbox claim, not a run attempt ordinal.
    pub claim_attempt_count: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InterruptRequest<'a> {
    #[serde(borrow, rename = "type")]
    kind: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_session_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_thread_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_turn_id: std::borrow::Cow<'a, str>,
}

pub fn require_claimed_active_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
) -> Stored<()> {
    require_claimed_interrupt(
        tx,
        claim,
        binding,
        attempt,
        session,
        InterruptScope::Ordinary,
    )
}

pub(super) fn require_claimed_generated_second_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
) -> Stored<()> {
    let thread = binding.thread.as_str();
    if !exact_generated_interrupt_binding(binding, attempt)
        || session.as_str() != format!("fixture-project:provider-session:{thread}")
    {
        return Err(conflict());
    }
    require_claimed_interrupt(
        tx,
        claim,
        binding,
        attempt,
        session,
        InterruptScope::GeneratedSecond,
    )
}

#[cfg(test)]
pub(super) fn require_claimed_wire_second_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
) -> Stored<()> {
    // A prior delivery is never retried against an uncertain live session.
    if claim.claim_attempt_count != 1
        || !exact_wire_second_interrupt_binding(binding, attempt)
        || session.as_str() != format!("fixture-project:provider-session:{}", binding.thread)
    {
        return Err(conflict());
    }
    require_claimed_interrupt(
        tx,
        claim,
        binding,
        attempt,
        session,
        InterruptScope::WireSecond,
    )
}

#[cfg(test)]
pub(super) fn exact_wire_second_interrupt_binding(
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
) -> bool {
    let thread = binding.thread.as_str();
    let Some(command) = fixture_run_command(binding) else {
        return false;
    };
    exact_fixture_root(binding, attempt, command)
        && binding.provider_thread.is_some_and(|provider_thread| {
            provider_thread.as_str()
                == format!("wire-acp:fixture-project:provider-session:{thread}")
        })
        && binding
            .provider_turn
            .is_some_and(|turn| turn.as_str() == format!("acp-text-turn:{attempt}:2"))
}

pub(super) fn exact_generated_interrupt_binding(
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
) -> bool {
    let thread = binding.thread.as_str();
    let Some(command) = fixture_run_command(binding) else {
        return false;
    };
    exact_fixture_root(binding, attempt, command)
        && binding.provider_thread.is_some_and(|native| {
            native.as_str() == format!("fixture-project:provider-thread:{thread}")
        })
        && binding.provider_turn.is_some_and(|turn| {
            turn.as_str()
                == format!("fixture-project:provider-turn:fixture-project:send:{thread}:{command}")
        })
}

fn fixture_run_command<'a>(binding: &TextBinding<'a>) -> Option<&'a str> {
    binding
        .run
        .as_str()
        .strip_prefix(&format!("fixture-project:run:{}:", binding.thread))
}

fn exact_fixture_root(binding: &TextBinding<'_>, attempt: &RunAttemptId, command: &str) -> bool {
    use uuid::{Uuid, Variant, Version};

    let canonical_v4 = |id: &str| {
        Uuid::try_parse(id).is_ok_and(|parsed| {
            parsed.get_variant() == Variant::RFC4122
                && parsed.get_version() == Some(Version::Random)
                && parsed.to_string() == id
        })
    };
    let thread = binding.thread.as_str();
    canonical_v4(thread)
        && canonical_v4(command)
        && binding.driver == "acp"
        && binding.instance.as_str() == super::project_preview::PREVIEW_INSTANCE
        && binding.node.as_str() == format!("fixture-project:root:{thread}:{command}")
        && attempt.as_str() == format!("fixture-project:attempt:{thread}:{command}")
}

#[derive(Clone, Copy)]
enum InterruptScope {
    Ordinary,
    GeneratedSecond,
    #[cfg(test)]
    WireSecond,
}

impl InterruptScope {
    fn ordinal(self) -> u64 {
        match self {
            Self::Ordinary => 1,
            Self::GeneratedSecond => 2,
            #[cfg(test)]
            Self::WireSecond => 2,
        }
    }

    fn wire_native_thread(self, _binding: &TextBinding<'_>) -> Option<String> {
        match self {
            #[cfg(test)]
            Self::WireSecond => Some(format!("wire-preview-native:{}", _binding.thread)),
            _ => None,
        }
    }
}

/// The durable second Start must have succeeded before the Stop intent can
/// be written. This does not prove a live handle or an interrupt claim.
#[cfg(test)]
pub(super) fn require_succeeded_wire_second_start(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
) -> Stored<()> {
    let command = fixture_run_command(binding).ok_or_else(conflict)?;
    let thread = binding.thread.as_str();
    let attempt = RunAttemptId::new(format!("fixture-project:attempt:{thread}:{command}"));
    if !exact_wire_second_interrupt_binding(binding, &attempt) {
        return Err(conflict());
    }
    let send = format!("fixture-project:send:{thread}:{command}");
    require_succeeded_second_start(tx, binding, &send, true)
}

fn require_succeeded_second_start(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    send: &str,
    wire: bool,
) -> Stored<()> {
    let started: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3
               AND effect_type='provider-turn.start' AND status='succeeded'
               AND attempt_count=1 AND lease_owner IS NULL AND lease_expires_at IS NULL
               AND completed_at=updated_at AND completed_at IS NOT NULL AND last_error IS NULL
               AND (?6=0 OR 1=(SELECT COUNT(*)
                   FROM orchestration_v2_effect_outbox
                   WHERE command_id=?2 AND thread_id=?3 AND effect_type='provider-turn.start'))
               AND CASE WHEN octet_length(payload_json)<=?5 AND json_valid(payload_json)
                   THEN json_extract(payload_json,'$.type')='provider-turn.start'
                    AND json_extract(payload_json,'$.runId')=?4
                    AND (SELECT COUNT(*) FROM json_each(payload_json))=2 ELSE 0 END
        )",
        params![
            format!("effect:{send}:provider-turn.start:{}", binding.run),
            send,
            binding.thread.as_str(),
            binding.run.as_str(),
            MAX_REQUEST_BYTES,
            wire,
        ],
        |row| row.get(0),
    )?;
    if !started {
        return Err(conflict());
    }
    Ok(())
}

fn require_claimed_interrupt(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    scope: InterruptScope,
) -> Stored<()> {
    let ordinal = scope.ordinal();
    let wire_native_thread = scope.wire_native_thread(binding);
    let native_thread = binding.provider_thread.ok_or_else(conflict)?.as_str();
    let native_turn = binding.provider_turn.ok_or_else(conflict)?.as_str();
    if binding.driver != "acp"
        || claim.claim_attempt_count == 0
        || ![
            claim.effect.as_str(),
            claim.worker_id,
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            binding.instance.as_str(),
            attempt.as_str(),
            session.as_str(),
            native_thread,
            native_turn,
        ]
        .into_iter()
        .all(entity)
    {
        return Err(conflict());
    }
    let (command_id, payload): (String, String) = tx
        .query_row(
            "SELECT command_id, payload_json FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND thread_id=?2 AND effect_type='provider-turn.interrupt'
               AND status='running' AND lease_owner=?3 AND lease_expires_at IS NULL
               AND typeof(attempt_count)='integer' AND attempt_count=?4
               AND completed_at IS NULL AND last_error IS NULL
               AND octet_length(command_id)<=4096
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
            params![
                claim.effect.as_str(),
                binding.thread.as_str(),
                claim.worker_id,
                claim.claim_attempt_count,
                MAX_REQUEST_BYTES,
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| conflict())?
        .ok_or_else(conflict)?;
    let request: InterruptRequest<'_> = serde_json::from_str(&payload).map_err(|_| conflict())?;
    if !entity(&command_id)
        || claim.effect.as_str()
            != format!("effect:{command_id}:provider-turn.interrupt:{native_turn}")
        || request.kind != "provider-turn.interrupt"
        || request.provider_session_id != session.as_str()
        || request.provider_thread_id != native_thread
        || request.provider_turn_id != native_turn
    {
        return Err(conflict());
    }

    let second = match scope {
        InterruptScope::Ordinary => None,
        InterruptScope::GeneratedSecond => Some((
            std::borrow::Cow::Borrowed(
                native_turn
                    .strip_prefix("fixture-project:provider-turn:")
                    .ok_or_else(conflict)?,
            ),
            "fixture-project:stop:",
        )),
        #[cfg(test)]
        InterruptScope::WireSecond => {
            let command = fixture_run_command(binding).ok_or_else(conflict)?;
            Some((
                std::borrow::Cow::Owned(format!(
                    "fixture-project:send:{}:{command}",
                    binding.thread
                )),
                "fixture-project:wire-stop:",
            ))
        }
    };
    if let Some((send, stop_prefix)) = second {
        if command_id != format!("{stop_prefix}{send}") {
            return Err(conflict());
        }
        require_succeeded_second_start(tx, binding, send.as_ref(), wire_native_thread.is_some())?;
    }

    require_current_running_attempt(tx, binding.thread, binding.run, attempt)
        .map_err(|_| conflict())?;
    let available: bool = tx
        .query_row(
            "SELECT EXISTS(
             SELECT 1 FROM orchestration_v2_projection_threads app
              JOIN orchestration_v2_projection_runs run ON run.thread_id=app.thread_id
              JOIN orchestration_v2_projection_run_attempts attempt ON attempt.run_id=run.run_id
              JOIN orchestration_v2_projection_nodes root ON root.run_id=run.run_id
              JOIN orchestration_v2_projection_provider_threads native ON native.provider_thread_id=?6
              JOIN orchestration_v2_projection_provider_sessions session ON session.provider_session_id=?8
              JOIN orchestration_v2_projection_provider_turns turn ON turn.provider_turn_id=?7
              JOIN orchestration_command_receipts receipt ON receipt.command_id=?9
              JOIN orchestration_events event ON event.sequence=receipt.result_sequence
              JOIN orchestration_v2_projection_turn_items item
                ON item.thread_id=app.thread_id AND item.run_id=run.run_id
               AND item.type='run_interrupt_request' AND item.provider_turn_id=turn.provider_turn_id
             WHERE app.thread_id=?1 AND app.archived_at IS NULL AND app.deleted_at IS NULL
               AND app.active_provider_thread_id=?6 AND app.provider_instance_id=?5
               AND run.run_id=?2 AND run.status='running' AND run.completed_at IS NULL
               AND run.provider_thread_id=?6 AND run.provider_instance_id=?5 AND run.ordinal=?11
               AND attempt.attempt_id=?4 AND attempt.thread_id=?1 AND attempt.status='running'
               AND attempt.provider_instance_id=?5 AND attempt.root_node_id=?3
               AND attempt.attempt_ordinal=1 AND attempt.provider_thread_id=?6
               AND (attempt.provider_turn_id IS NULL OR attempt.provider_turn_id=?7)
               AND root.node_id=?3 AND root.root_node_id=?3 AND root.parent_node_id IS NULL
               AND root.thread_id=?1 AND root.provider_thread_id=?6 AND root.kind='root_turn'
               AND root.status='running' AND root.completed_at IS NULL
               AND (root.provider_turn_id IS NULL OR root.provider_turn_id=?7)
               AND native.thread_id=?1 AND native.provider_instance_id=?5 AND native.driver='acp'
               AND native.provider_session_id=?8 AND native.status='active'
               AND (native.owner_node_id IS NULL OR native.owner_node_id=?3)
               AND (?12 IS NULL OR (
                   native.owner_node_id IS NULL AND native.first_run_ordinal=1
                   AND native.last_run_ordinal=2 AND event.occurred_at=receipt.accepted_at
                   AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_events
                            WHERE command_id=?9 LIMIT 2))=1
               ))
               AND session.thread_id=?1 AND session.provider_instance_id=?5
               AND session.driver='acp' AND session.status='ready'
               AND turn.thread_id=?1 AND turn.provider_thread_id=?6 AND turn.node_id=?3
               AND turn.run_attempt_id=?4 AND turn.status='running' AND turn.completed_at IS NULL
               AND turn.ordinal=?11
               AND receipt.aggregate_kind='thread' AND receipt.aggregate_id=?1
               AND receipt.command_type='run.interrupt' AND receipt.status='accepted'
               AND receipt.error IS NULL AND receipt.result_sequence>0
               AND event.command_id=?9 AND event.aggregate_kind='thread' AND event.stream_id=?1
               AND event.actor_kind='server' AND event.event_type='turn-item.updated'
               AND event.application_event_version=2
               AND item.node_id=?3 AND item.provider_thread_id=?6 AND item.status='completed'
               AND item.parent_item_id IS NULL
               AND octet_length(item.payload_json)<=?10 AND octet_length(event.payload_json)<=?10
               AND item.payload_json=event.payload_json
               AND CASE WHEN octet_length(event.metadata_json)<=?10
                             AND json_valid(event.metadata_json) THEN
                     json_extract(event.metadata_json,'$.runId')=?2
                     AND json_extract(event.metadata_json,'$.nodeId')=?3
                     AND json_extract(event.metadata_json,'$.providerInstanceId')=?5
                     AND json_type(event.metadata_json,'$.driver') IS NULL
                     AND json_type(event.metadata_json,'$.rawEventId') IS NULL
                   ELSE 0 END
               AND CASE WHEN octet_length(app.payload_json)<=?10
                             AND json_valid(app.payload_json) THEN
                     json_extract(app.payload_json,'$.id')=?1
                     AND json_extract(app.payload_json,'$.activeProviderThreadId')=?6
                     AND json_extract(app.payload_json,'$.providerInstanceId')=?5
                     AND json_type(app.payload_json,'$.archivedAt')='null'
                     AND json_type(app.payload_json,'$.deletedAt')='null'
                   ELSE 0 END
               AND CASE WHEN octet_length(run.payload_json)<=?10
                             AND json_valid(run.payload_json) THEN
                     json_extract(run.payload_json,'$.providerThreadId')=?6
                     AND json_extract(run.payload_json,'$.providerInstanceId')=?5
                     AND json_extract(run.payload_json,'$.rootNodeId')=?3
                     AND (?11=1 OR json_extract(run.payload_json,'$.ordinal')=?11)
                     AND json_type(run.payload_json,'$.completedAt')='null'
                   ELSE 0 END
               AND CASE WHEN octet_length(attempt.payload_json)<=?10
                             AND json_valid(attempt.payload_json) THEN
                     json_extract(attempt.payload_json,'$.id')=?4
                     AND json_extract(attempt.payload_json,'$.runId')=?2
                     AND json_extract(attempt.payload_json,'$.rootNodeId')=?3
                     AND json_extract(attempt.payload_json,'$.providerThreadId')=?6
                     AND json_extract(attempt.payload_json,'$.providerInstanceId')=?5
                     AND json_extract(attempt.payload_json,'$.status')='running'
                     AND (?12 IS NULL OR json_extract(attempt.payload_json,'$.nativeThreadId')=?12)
                     AND ((attempt.provider_turn_id IS NULL
                           AND json_type(attempt.payload_json,'$.providerTurnId')='null')
                          OR json_extract(attempt.payload_json,'$.providerTurnId')=attempt.provider_turn_id)
                   ELSE 0 END
               AND CASE WHEN octet_length(root.payload_json)<=?10
                             AND json_valid(root.payload_json) THEN
                     json_extract(root.payload_json,'$.id')=?3
                     AND json_extract(root.payload_json,'$.threadId')=?1
                     AND json_extract(root.payload_json,'$.runId')=?2
                     AND json_extract(root.payload_json,'$.providerThreadId')=?6
                     AND json_extract(root.payload_json,'$.status')='running'
                     AND json_type(root.payload_json,'$.completedAt')='null'
                     AND ((root.provider_turn_id IS NULL
                           AND json_type(root.payload_json,'$.providerTurnId')='null')
                          OR json_extract(root.payload_json,'$.providerTurnId')=root.provider_turn_id)
                   ELSE 0 END
               AND CASE WHEN json_valid(item.payload_json) THEN
                     json_extract(item.payload_json,'$.id')=item.turn_item_id
                     AND json_extract(item.payload_json,'$.threadId')=?1
                     AND json_extract(item.payload_json,'$.runId')=?2
                     AND json_extract(item.payload_json,'$.nodeId')=?3
                     AND json_extract(item.payload_json,'$.providerThreadId')=?6
                     AND json_extract(item.payload_json,'$.providerTurnId')=?7
                     AND json_extract(item.payload_json,'$.type')='run_interrupt_request'
                     AND json_extract(item.payload_json,'$.status')='completed'
                   ELSE 0 END
               AND CASE WHEN octet_length(native.payload_json)<=?10
                             AND json_valid(native.payload_json) THEN
                     json_extract(native.payload_json,'$.id')=?6
                     AND json_extract(native.payload_json,'$.appThreadId')=?1
                     AND json_extract(native.payload_json,'$.providerSessionId')=?8
                     AND json_extract(native.payload_json,'$.providerInstanceId')=?5
                     AND json_extract(native.payload_json,'$.driver')='acp'
                     AND json_extract(native.payload_json,'$.status')='active'
                     AND (?12 IS NULL OR (
                         json_type(native.payload_json,'$.ownerNodeId')='null'
                         AND json_extract(native.payload_json,'$.firstRunOrdinal')=1
                         AND json_extract(native.payload_json,'$.lastRunOrdinal')=2
                         AND json_type(native.payload_json,'$.nativeThreadRef')='object'
                         AND (SELECT COUNT(*) FROM json_each(native.payload_json)
                              WHERE key='nativeThreadRef')=1
                         AND json_extract(native.payload_json,'$.nativeThreadRef.driver')='acp'
                         AND json_extract(native.payload_json,'$.nativeThreadRef.nativeId')=?12
                         AND json_extract(native.payload_json,'$.nativeThreadRef.strength')='strong'
                         AND (SELECT COUNT(*) FROM json_each(native.payload_json,'$.nativeThreadRef'))=3
                     ))
                   ELSE 0 END
               AND CASE WHEN octet_length(turn.payload_json)<=?10
                             AND json_valid(turn.payload_json) THEN
                     json_extract(turn.payload_json,'$.id')=?7
                     AND json_extract(turn.payload_json,'$.providerThreadId')=?6
                     AND json_extract(turn.payload_json,'$.nodeId')=?3
                     AND json_extract(turn.payload_json,'$.runAttemptId')=?4
                     AND json_extract(turn.payload_json,'$.status')='running'
                     AND (?11=1 OR json_extract(turn.payload_json,'$.ordinal')=?11)
                     AND json_type(turn.payload_json,'$.completedAt')='null'
                     AND (?12 IS NULL OR (
                         json_type(turn.payload_json,'$.nativeTurnRef')='null'
                         AND (SELECT COUNT(*) FROM json_each(turn.payload_json)
                              WHERE key='nativeTurnRef')=1
                         AND (SELECT COUNT(*) FROM json_each(turn.payload_json)
                              WHERE key='nativeThreadRef')=1
                         AND json_type(turn.payload_json,'$.nativeThreadRef')='object'
                         AND json_extract(turn.payload_json,'$.nativeThreadRef.driver')='acp'
                         AND json_extract(turn.payload_json,'$.nativeThreadRef.nativeId')=?12
                         AND json_extract(turn.payload_json,'$.nativeThreadRef.strength')='strong'
                         AND (SELECT COUNT(*) FROM json_each(turn.payload_json,'$.nativeThreadRef'))=3
                     ))
                   ELSE 0 END
               AND CASE WHEN octet_length(session.payload_json)<=?10
                             AND json_valid(session.payload_json) THEN
                     json_extract(session.payload_json,'$.id')=?8
                     AND json_extract(session.payload_json,'$.providerInstanceId')=?5
                     AND json_extract(session.payload_json,'$.driver')='acp'
                     AND json_extract(session.payload_json,'$.status')='ready'
                   ELSE 0 END
             )",
            params![
                binding.thread.as_str(),
                binding.run.as_str(),
                binding.node.as_str(),
                attempt.as_str(),
                binding.instance.as_str(),
                native_thread,
                native_turn,
                session.as_str(),
                command_id,
                MAX_RECORD_BYTES,
                ordinal,
                wire_native_thread,
            ],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if !available {
        return Err(conflict());
    }
    Ok(())
}

fn entity(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4096 && s.trim() == s && !s.chars().any(char::is_control)
}

fn conflict() -> StoreError {
    StoreError("active interrupt claim delivery fence conflict".into())
}
