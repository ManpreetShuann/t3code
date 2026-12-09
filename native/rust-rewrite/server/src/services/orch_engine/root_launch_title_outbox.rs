//! Exact one-shot fixture title outbox transition on the caller's write transaction.
//!
//! The caller proves the owned launch and runs only its pure local generator.
//! Propagate any error and commit only after the title completion event, projection,
//! receipt, and exact effect settlement have all succeeded.
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Transaction, named_params};
use serde_json::Value;
use uuid::{Uuid, Variant, Version};

use crate::services::orchestration::db::{StoreError, Stored};

use super::effect::PendingEffect;

const GENERATE: &str = "thread-title.generate";
const LEASE_SECONDS: i64 = 30;

#[must_use = "a claimed title row must be settled before the transaction commits"]
pub(super) struct InitialTitleLease<'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    effect: &'tx PendingEffect,
    payload: String,
    admitted: String,
    claimed: String,
    expires: String,
    worker: String,
}

pub(super) fn claim_fresh_initial_title<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    effect: &'tx PendingEffect,
    admitted_at: Timestamp,
    now: Timestamp,
) -> Stored<InitialTitleLease<'tx, 'conn>> {
    if admitted_at > now || tx.is_autocommit() {
        return Err(refused());
    }
    let payload = verified_payload(effect)?;
    let admitted = stamp(admitted_at);
    let claimed = stamp(now);
    let expires = stamp(
        now.checked_add(SignedDuration::from_secs(LEASE_SECONDS))
            .map_err(|_| refused())?,
    );
    let worker = format!("offline-initial-title:{}", Uuid::new_v4());
    let changed = tx.execute(
        "UPDATE orchestration_v2_effect_outbox
         SET status='running', attempt_count=1, lease_owner=:worker,
             lease_expires_at=:expires, updated_at=:claimed
         WHERE effect_id=:effect AND command_id=:command AND thread_id=:thread
           AND effect_type='thread-title.generate' AND payload_json=:payload
           AND status='pending' AND typeof(attempt_count)='integer' AND attempt_count=0
           AND created_at=:admitted AND available_at=:admitted
           AND available_at<=:claimed AND updated_at=:admitted
           AND lease_owner IS NULL AND lease_expires_at IS NULL
           AND completed_at IS NULL AND last_error IS NULL",
        named_params! {
            ":effect":effect.id.as_str(), ":command":effect.command_id.as_str(),
            ":thread":effect.thread_id.as_str(), ":payload":payload,
            ":admitted":admitted, ":claimed":claimed, ":expires":expires, ":worker":worker,
        },
    )?;
    if changed != 1 {
        return Err(refused());
    }
    Ok(InitialTitleLease {
        tx,
        effect,
        payload,
        admitted,
        claimed,
        expires,
        worker,
    })
}

impl InitialTitleLease<'_, '_> {
    /// Called only after the owning transaction has applied canonical completion.
    /// A generator result that preserves the seed is still an applied completion.
    pub(super) fn settle_applied(self, now: Timestamp) -> Stored<()> {
        let finished = stamp(now);
        if finished < self.claimed || finished >= self.expires {
            return Err(refused());
        }
        let changed = self.tx.execute(
            "UPDATE orchestration_v2_effect_outbox
             SET status='succeeded', lease_owner=NULL, lease_expires_at=NULL,
                 updated_at=:finished, completed_at=:finished
             WHERE effect_id=:effect AND command_id=:command AND thread_id=:thread
               AND effect_type='thread-title.generate' AND payload_json=:payload
               AND status='running' AND typeof(attempt_count)='integer' AND attempt_count=1
               AND created_at=:admitted AND available_at=:admitted AND updated_at=:claimed
               AND lease_owner=:worker AND lease_expires_at=:expires
               AND completed_at IS NULL AND last_error IS NULL",
            named_params! {
                ":effect":self.effect.id.as_str(), ":command":self.effect.command_id.as_str(),
                ":thread":self.effect.thread_id.as_str(), ":payload":self.payload,
                ":admitted":self.admitted, ":claimed":self.claimed,
                ":expires":self.expires, ":worker":self.worker, ":finished":finished,
            },
        )?;
        if changed != 1 {
            return Err(refused());
        }
        Ok(())
    }
}

fn verified_payload(effect: &PendingEffect) -> Stored<String> {
    let command = effect.command_id.as_str();
    let thread = effect.thread_id.as_str();
    if effect.request.kind.as_str() != GENERATE
        || effect.id.as_str() != format!("effect:{command}:{GENERATE}")
        || effect.available_at.is_some()
        || !canonical_uuid(command)
        || !canonical_uuid(thread)
        || command == thread
    {
        return Err(refused());
    }
    let wire = effect.request.to_wire();
    let fields = wire.as_object().ok_or_else(refused)?;
    let kind = fields
        .get("kind")
        .and_then(Value::as_object)
        .ok_or_else(refused)?;
    let message = kind
        .get("messageId")
        .and_then(Value::as_str)
        .ok_or_else(refused)?;
    if fields.len() != 2
        || kind.len() != 2
        || kind.get("type").and_then(Value::as_str) != Some("initial")
        || !canonical_uuid(message)
        || message == command
        || message == thread
    {
        return Err(refused());
    }
    Ok(wire.to_string())
}

fn canonical_uuid(raw: &str) -> bool {
    Uuid::parse_str(raw).is_ok_and(|id| {
        id.get_variant() == Variant::RFC4122
            && id.get_version() == Some(Version::Random)
            && id.hyphenated().to_string() == raw
    })
}

fn stamp(at: Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn refused() -> StoreError {
    StoreError("The verified initial title effect cannot be claimed or settled.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::TransactionBehavior;
    use serde_json::json;

    use crate::services::orch_engine::{
        effect::EffectRequest,
        ids::{CommandId, ThreadId},
        outbox_sqlite::SqliteOutbox,
    };
    use crate::services::orchestration::db::Store;

    fn example() -> (Store, PendingEffect, Timestamp) {
        let store = Store::open_memory().unwrap();
        let effect = PendingEffect::deterministic(
            CommandId::new("fd492231-c73a-4194-9b51-248fd94358f4"),
            ThreadId::new("80bac76d-c62d-4300-be9c-0baa83f21550"),
            EffectRequest::decode(&json!({
                "type":GENERATE,
                "kind":{"type":"initial","messageId":"ce83d11c-a59d-4626-b1d1-4b5d4727f177"}
            }))
            .unwrap(),
        );
        let at = "2026-12-08T20:00:00Z".parse().unwrap();
        SqliteOutbox::enqueue_in(store.connection(), std::slice::from_ref(&effect), at).unwrap();
        (store, effect, at)
    }

    #[test]
    fn applied_title_lease_and_receipt_can_roll_back_together() {
        let (store, effect, at) = example();
        for commit in [false, true] {
            let conn = store.connection();
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).unwrap();
            let lease = claim_fresh_initial_title(&tx, &effect, at, at).unwrap();
            assert!(claim_fresh_initial_title(&tx, &effect, at, at).is_err());
            tx.execute_batch("CREATE TABLE title_completion_proof (receipt TEXT); INSERT INTO title_completion_proof VALUES ('applied')").unwrap();
            lease.settle_applied(at).unwrap();
            if commit {
                tx.commit().unwrap();
            } else {
                tx.rollback().unwrap();
            }
            let (status, attempts, worker, expires, completed): (
                String, i64, Option<String>, Option<String>, Option<String>
            ) = conn.query_row(
                "SELECT status,attempt_count,lease_owner,lease_expires_at,completed_at FROM orchestration_v2_effect_outbox",
                [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
            ).unwrap();
            assert_eq!(status, if commit { "succeeded" } else { "pending" });
            assert_eq!(attempts, i64::from(commit));
            assert_eq!(
                (worker, expires, completed),
                (None, None, commit.then(|| stamp(at)))
            );
            let applied: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='title_completion_proof')",
                [], |r| r.get(0),
            ).unwrap();
            assert_eq!(applied, commit);
        }
    }

    #[test]
    fn refuses_noncanonical_outbox_and_changed_or_expired_leases() {
        let (store, effect, at) = example();
        let conn = store.connection();
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).unwrap();
        let earlier = at.checked_add(SignedDuration::from_secs(-1)).unwrap();
        assert!(claim_fresh_initial_title(&tx, &effect, at, earlier).is_err());
        tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET payload_json=payload_json || ' '",
            [],
        )
        .unwrap();
        assert!(claim_fresh_initial_title(&tx, &effect, at, at).is_err());
        tx.rollback().unwrap();

        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).unwrap();
        let lease = claim_fresh_initial_title(&tx, &effect, at, at).unwrap();
        tx.execute(
            "UPDATE orchestration_v2_effect_outbox SET lease_owner='other'",
            [],
        )
        .unwrap();
        assert!(lease.settle_applied(at).is_err());
        tx.rollback().unwrap();

        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate).unwrap();
        let lease = claim_fresh_initial_title(&tx, &effect, at, at).unwrap();
        let expires = at
            .checked_add(SignedDuration::from_secs(LEASE_SECONDS))
            .unwrap();
        assert!(lease.settle_applied(expires).is_err());
        tx.rollback().unwrap();
    }
}
