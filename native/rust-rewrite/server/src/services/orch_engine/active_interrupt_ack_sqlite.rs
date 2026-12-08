//! Passive acknowledgement for a claimed, delivered ACP interrupt fixture.

use rusqlite::{Transaction, TransactionBehavior, params};

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    active_interrupt_claim_sqlite::{
        BoundSecondInterruptScope, FirstInterruptReceipt, InterruptDeliveryClaim,
        require_claimed_bound_second_interrupt, require_claimed_first_interrupt,
        require_claimed_generated_second_interrupt,
    },
    ids::{ProviderSessionId, RunAttemptId, Timestamp},
    ingest::TextBinding,
};

use super::active_interrupt_claim_sqlite::require_claimed_wire_second_interrupt;

#[derive(Clone, Copy)]
enum InterruptAckScope<'a> {
    First(FirstInterruptReceipt<'a>),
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
        InterruptAckScope::First(FirstInterruptReceipt::RunInterrupt),
    )
}

/// Caller has proved the ordinary cancellation belongs to this live route.
pub(super) fn acknowledge_claimed_first_interrupt_in(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    acknowledged_at: &Timestamp,
    receipt: FirstInterruptReceipt<'_>,
) -> Stored<()> {
    acknowledge_interrupt_in(
        tx,
        claim,
        binding,
        attempt,
        session,
        acknowledged_at,
        InterruptAckScope::First(receipt),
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

/// The owner supplies the claim timestamp observed during delivery and an
/// independently confirmed terminal timestamp from that same held ACP peer.
/// Use only inside the enclosing terminal settlement transaction.
#[allow(dead_code, reason = "consumed only by the private second Stop owner")]
pub(super) fn acknowledge_claimed_bound_second_interrupt_in(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    scope: &BoundSecondInterruptScope<'_>,
    claimed_at: &Timestamp,
    terminal_at: &Timestamp,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
    require_claimed_bound_second_interrupt(tx, claim, scope)?;
    let observed = claimed_timestamp(tx, claim)?;
    if observed != claimed_at.as_str()
        || !bound_second_ack_order(&observed, terminal_at.as_str(), acknowledged_at.as_str())
    {
        return Err(conflict());
    }
    acknowledge_matching_claim_in(tx, claim, &scope.binding(), &observed, acknowledged_at)
}

fn bound_second_ack_order(claimed: &str, terminal: &str, acknowledged: &str) -> bool {
    timestamp(claimed)
        .zip(timestamp(terminal))
        .zip(timestamp(acknowledged))
        .is_some_and(|((claimed, terminal), acknowledged)| {
            claimed <= terminal && terminal <= acknowledged
        })
}

fn acknowledge_interrupt(
    store: &Store,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    session: &ProviderSessionId,
    acknowledged_at: &Timestamp,
    scope: InterruptAckScope<'_>,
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
    scope: InterruptAckScope<'_>,
) -> Stored<()> {
    let acknowledged = timestamp(acknowledged_at.as_str()).ok_or_else(conflict)?;
    match scope {
        InterruptAckScope::First(receipt) => {
            require_claimed_first_interrupt(tx, claim, binding, attempt, session, receipt)?;
        }
        InterruptAckScope::GeneratedSecond => {
            require_claimed_generated_second_interrupt(tx, claim, binding, attempt, session)?;
        }
        InterruptAckScope::WireSecond => {
            require_claimed_wire_second_interrupt(tx, claim, binding, attempt, session)?;
        }
    }

    let claimed_at = claimed_timestamp(tx, claim)?;
    if timestamp(&claimed_at).is_none_or(|at| at > acknowledged) {
        return Err(conflict());
    }
    acknowledge_matching_claim_in(tx, claim, binding, &claimed_at, acknowledged_at)
}

fn claimed_timestamp(tx: &Transaction<'_>, claim: &InterruptDeliveryClaim<'_>) -> Stored<String> {
    tx.query_row(
        "SELECT updated_at FROM orchestration_v2_effect_outbox
         WHERE effect_id=?1 AND typeof(updated_at)='text'
           AND octet_length(updated_at)<=35",
        [claim.effect.as_str()],
        |row| row.get(0),
    )
    .map_err(|_| conflict())
}

fn acknowledge_matching_claim_in(
    tx: &Transaction<'_>,
    claim: &InterruptDeliveryClaim<'_>,
    binding: &TextBinding<'_>,
    claimed_at: &str,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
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
    use super::{bound_second_ack_order, timestamp};

    #[test]
    fn bound_second_ack_requires_claim_then_observed_terminal_then_confirmation() {
        let claim = "2026-12-08T00:01:45.123Z";
        let terminal = "2026-12-08T00:01:45.124Z";
        let ack = "2026-12-08T00:01:45.125Z";
        assert!(bound_second_ack_order(claim, terminal, ack));
        assert!(bound_second_ack_order(claim, claim, claim));
        assert!(!bound_second_ack_order(terminal, claim, ack));
        assert!(!bound_second_ack_order(claim, ack, terminal));
        assert!(!bound_second_ack_order(claim, "2026-12-08T00:01:45Z", ack));
    }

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
