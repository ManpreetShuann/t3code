//! Passive acknowledgement for a claimed, delivered ACP interrupt fixture.

use rusqlite::{Transaction, TransactionBehavior, params};

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    active_interrupt_claim_sqlite::{
        InterruptDeliveryClaim, require_claimed_active_interrupt,
        require_claimed_generated_second_interrupt,
    },
    ids::{ProviderSessionId, RunAttemptId, Timestamp},
    ingest::TextBinding,
};

use super::active_interrupt_claim_sqlite::require_claimed_wire_second_interrupt;

#[derive(Clone, Copy)]
enum InterruptAckScope {
    Ordinary,
    GeneratedSecond,
    WireSecond,
}

/// After the adapter returns success, recheck the claimed generation and
/// its still-active turn before acknowledging the outbox row. This records
/// delivery only: it does not settle the turn, publish, or notify a worker.
pub fn acknowledge_claimed_active_interrupt(
    store: &Store,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
    acknowledge_interrupt(
        store,
        claim,
        binding,
        attempt,
        session,
        acknowledged_at,
        InterruptAckScope::Ordinary,
    )
}

/// Caller has proved the ordinary cancellation belongs to this live route.
pub(super) fn acknowledge_claimed_active_interrupt_in(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
    acknowledge_interrupt_in(
        tx,
        claim,
        binding,
        attempt,
        session,
        acknowledged_at,
        InterruptAckScope::Ordinary,
    )
}

pub(super) fn acknowledge_claimed_generated_second_interrupt(
    store: &Store,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
    acknowledge_interrupt(
        store,
        claim,
        binding,
        attempt,
        session,
        acknowledged_at,
        InterruptAckScope::GeneratedSecond,
    )
}

/// The caller must already have validated the confirmed wire cancellation
/// and terminal frames for this exact session and turn.
pub(super) fn acknowledge_claimed_wire_second_interrupt_in(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
    acknowledge_interrupt_in(
        tx,
        claim,
        binding,
        attempt,
        session,
        acknowledged_at,
        InterruptAckScope::WireSecond,
    )
}

fn acknowledge_interrupt(
    store: &Store,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    acknowledged_at: &Timestamp,
    scope: InterruptAckScope,
) -> Stored<()> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    acknowledge_interrupt_in(
        &tx,
        claim,
        binding,
        attempt,
        session,
        acknowledged_at,
        scope,
    )?;
    tx.commit()?;
    Ok(())
}

fn acknowledge_interrupt_in(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    acknowledged_at: &Timestamp,
    scope: InterruptAckScope,
) -> Stored<()> {
    let acknowledged = timestamp(acknowledged_at.as_str()).ok_or_else(conflict)?;
    match scope {
        InterruptAckScope::Ordinary => {
            require_claimed_active_interrupt(tx, claim, binding, attempt, session)?;
        }
        InterruptAckScope::GeneratedSecond => {
            require_claimed_generated_second_interrupt(tx, claim, binding, attempt, session)?;
        }
        InterruptAckScope::WireSecond => {
            require_claimed_wire_second_interrupt(tx, claim, binding, attempt, session)?;
        }
    }

    let claimed_at: String = tx
        .query_row(
            "SELECT updated_at FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND typeof(updated_at)='text'
               AND octet_length(updated_at)<=35",
            [claim.effect.as_str()],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if timestamp(&claimed_at).is_none_or(|at| at > acknowledged) {
        return Err(conflict());
    }

    let changed = tx.execute(
        "UPDATE orchestration_v2_effect_outbox
         SET status='succeeded', lease_owner=NULL, lease_expires_at=NULL,
             updated_at=?1, completed_at=?1, last_error=NULL
         WHERE effect_id=?2 AND thread_id=?3 AND effect_type='provider-turn.interrupt'
           AND status='running' AND lease_owner=?4 AND attempt_count=?5
           AND updated_at=?6 AND lease_expires_at IS NULL AND completed_at IS NULL",
        params![
            acknowledged_at.as_str(),
            claim.effect.as_str(),
            binding.thread.as_str(),
            claim.worker_id,
            claim.claim_attempt_count,
            claimed_at,
        ],
    )?;
    if changed != 1 {
        return Err(conflict());
    }
    Ok(())
}

// Match SqliteOutbox's UTC millisecond storage representation. Acknowledged
// timestamps may equal the claim instant, but may not precede it.
fn timestamp(value: &str) -> Option<jiff::Timestamp> {
    if value.len() != 24 || !value.ends_with('Z') {
        return None;
    }
    let instant = value.parse::<jiff::Timestamp>().ok()?;
    (instant.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == value).then_some(instant)
}

fn conflict() -> StoreError {
    StoreError("active interrupt acknowledgement fence conflict".into())
}

#[cfg(test)]
mod tests {
    use super::timestamp;

    #[test]
    fn only_accepts_canonical_outbox_timestamps() {
        assert!(timestamp("2026-12-06T19:00:00.123Z").is_some());
        for invalid in [
            "2026-12-06T19:00:00Z",
            "2026-12-06T19:00:00.123456Z",
            "2026-12-06T19:00:00.123+00:00",
            "2026-02-30T19:00:00.123Z",
            "2026-12-06t19:00:00.123z",
        ] {
            assert!(timestamp(invalid).is_none(), "{invalid}");
        }
    }
}
