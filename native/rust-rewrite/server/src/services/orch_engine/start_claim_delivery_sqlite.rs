//! Read-only pre-call checks for the ordinary-root fixture on one transaction.
//!
//! Passing proves only that this transaction's snapshot contains the running
//! claim and the matching, not-yet-begun projected turn. The caller must
//! already own the fresh claim, and must revalidate after leaving this
//! transaction. The original claim clears lease_expires_at; a non-NULL
//! value is outside this narrow scope. Nothing here reserves or delivers.

use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;

use crate::services::{
    orch_engine::{
        ids::EffectId, run_start_sqlite::RunStartTarget,
        start_delivery_sqlite::require_ordinary_start_delivery,
    },
    orchestration::db::{StoreError, Stored},
};

// Accommodates a 4096-byte entity even when all its bytes are JSON-escaped.
const MAX_REQUEST_BYTES: i64 = 32 * 1024;

pub struct StartDeliveryClaim<'a> {
    pub effect: &'a EffectId,
    pub worker_id: &'a str,
    /// Exact generation returned by the claim, not the projected run attempt.
    pub claim_attempt_count: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRequest<'a> {
    #[serde(borrow, rename = "type")]
    kind: std::borrow::Cow<'a, str>,
    #[serde(borrow, rename = "runId")]
    run_id: std::borrow::Cow<'a, str>,
}

/// Applies the equivalent of the claimed-start guard to indexed identity
/// fields and the exact original payload, then checks the delivery target on
/// the same snapshot. A typed decoder refuses duplicate or extended fields.
pub fn require_claimed_ordinary_start_delivery(
    tx: &Transaction<'_>,
    claim: &StartDeliveryClaim<'_>,
    target: &RunStartTarget<'_>,
) -> Stored<()> {
    require_current_start_claim(tx, claim, target)?;
    require_ordinary_start_delivery(tx, target)
}

/// Verify only durable ownership. The caller owns the projection-phase check
/// in this transaction; a preparing run is not yet eligible for delivery.
pub(super) fn require_current_start_claim(
    tx: &Transaction<'_>,
    claim: &StartDeliveryClaim<'_>,
    target: &RunStartTarget<'_>,
) -> Stored<()> {
    if ![
        claim.effect.as_str(),
        claim.worker_id,
        target.thread.as_str(),
        target.run.as_str(),
    ]
    .into_iter()
    .all(entity)
        || claim.claim_attempt_count == 0
    {
        return Err(conflict());
    }

    let payload: String = tx
        .query_row(
            "SELECT payload_json
             FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND thread_id=?2
               AND effect_type='provider-turn.start' AND status='running'
               AND lease_owner=?3 AND lease_expires_at IS NULL
               AND typeof(attempt_count)='integer' AND attempt_count=?4
               AND completed_at IS NULL AND last_error IS NULL
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
            params![
                claim.effect.as_str(),
                target.thread.as_str(),
                claim.worker_id,
                claim.claim_attempt_count,
                MAX_REQUEST_BYTES,
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| conflict())?
        .ok_or_else(conflict)?;
    let request: StartRequest<'_> = serde_json::from_str(&payload).map_err(|_| conflict())?;
    if request.kind != "provider-turn.start" || request.run_id != target.run.as_str() {
        return Err(conflict());
    }
    Ok(())
}

fn entity(s: &str) -> bool {
    !s.is_empty() && s.len() <= 4096 && s.trim() == s && !s.chars().any(char::is_control)
}

fn conflict() -> StoreError {
    StoreError("ordinary root start claim delivery fence conflict".into())
}
