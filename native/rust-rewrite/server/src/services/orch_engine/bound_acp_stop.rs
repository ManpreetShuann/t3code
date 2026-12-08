//! A one-shot handoff from a durable ordinary root Stop claim to an
//! already-open ACP session. No transport is opened, no state is written,
//! and a wire acknowledgement does not settle the app's run.

use rusqlite::{Connection, Params};
use serde_json::Value;

use crate::acp_provider_adapter::AcpProviderAdapter;
use crate::services::orchestration::db::{Store, StoreError, Stored};

use super::{
    active_interrupt_claim_sqlite::{
        FirstInterruptReceipt, InterruptDeliveryClaim, require_claimed_first_interrupt,
    },
    ids::{
        NodeId, ProviderInstanceId, ProviderSessionId, ProviderThreadId, ProviderTurnId,
        RunAttemptId, RunId, ThreadId,
    },
    ingest::TextBinding,
    provider::{Adapted, InterruptInput, ProviderSession},
    turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_acp_wire_interrupt},
};

const MAX_RECORD_BYTES: i64 = 512 * 1024;

/// Exact identities held by the single route owner for an ordinary first
/// root turn. The native session ID is the ACP-provided ID, distinct from the
/// T3 provider session record ID.
pub struct BoundAcpStopRoute<'a> {
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub root: &'a NodeId,
    pub instance: &'a ProviderInstanceId,
    pub session: &'a ProviderSessionId,
    pub provider_thread: &'a ProviderThreadId,
    pub provider_turn: &'a ProviderTurnId,
    pub native_session: &'a str,
}

/// Owns the checked payload and borrows the exact live wire handle. Only its
/// constructor can issue it. This is not a reservation: the caller must
/// serialize the check and delivery with release or replacement of its route.
#[must_use = "a checked Stop has no effect until it is dispatched"]
pub struct CheckedAcpStop<'a> {
    live: &'a dyn ProviderSession,
    payload: InterruptInput,
}

impl CheckedAcpStop<'_> {
    pub async fn dispatch(self) -> Adapted<()> {
        // WireSession and its worker independently reject another thread,
        // native peer or inactive turn. No replacement transport is opened.
        self.live.interrupt_turn(self.payload).await
    }
}

pub fn prepare_ordinary_bound_acp_stop<'a>(
    store: &Store,
    claim: &InterruptDeliveryClaim<'_>,
    route: BoundAcpStopRoute<'_>,
    adapter: &AcpProviderAdapter,
    live: &'a dyn ProviderSession,
) -> Stored<CheckedAcpStop<'a>> {
    prepare_bound_acp_first_stop(
        store,
        claim,
        route,
        adapter,
        live,
        FirstInterruptReceipt::RunInterrupt,
    )
}

pub(super) fn prepare_bound_acp_first_stop<'a>(
    store: &Store,
    claim: &InterruptDeliveryClaim<'_>,
    route: BoundAcpStopRoute<'_>,
    adapter: &AcpProviderAdapter,
    live: &'a dyn ProviderSession,
    receipt: FirstInterruptReceipt<'_>,
) -> Stored<CheckedAcpStop<'a>> {
    require_first_generation(claim)?;
    let db = store.connection();
    let tx = db.unchecked_transaction().map_err(|_| conflict())?;
    require_claimed_first_interrupt(
        &tx,
        claim,
        &TextBinding {
            thread: route.thread,
            run: route.run,
            node: route.root,
            driver: "acp",
            instance: route.instance,
            provider_thread: Some(route.provider_thread),
            provider_turn: Some(route.provider_turn),
        },
        route.attempt,
        route.session,
        receipt,
    )?;

    // These statements are fixed and run in the same snapshot as the lease
    // fence. Do not accept caller-supplied JSON in place of projected records.
    let app = record(
        &tx,
        "SELECT payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND octet_length(payload_json)<=?2",
        (route.thread.as_str(), MAX_RECORD_BYTES),
    )?;
    let provider = record(
        &tx,
        "SELECT payload_json FROM orchestration_v2_projection_provider_threads
         WHERE provider_thread_id=?1 AND octet_length(payload_json)<=?2",
        (route.provider_thread.as_str(), MAX_RECORD_BYTES),
    )?;
    let turn = record(
        &tx,
        "SELECT payload_json FROM orchestration_v2_projection_provider_turns
         WHERE provider_turn_id=?1 AND octet_length(payload_json)<=?2",
        (route.provider_turn.as_str(), MAX_RECORD_BYTES),
    )?;
    let attempt = record(
        &tx,
        "SELECT payload_json FROM orchestration_v2_projection_run_attempts
         WHERE attempt_id=?1 AND octet_length(payload_json)<=?2",
        (route.attempt.as_str(), MAX_RECORD_BYTES),
    )?;
    require_native_session(route.native_session, &provider, &turn, &attempt)?;

    let payload = prepare_bound_acp_wire_interrupt(
        BoundInterrupt {
            thread: route.thread,
            provider_thread: route.provider_thread,
            provider_turn: route.provider_turn,
            session_id: route.session,
            instance: route.instance,
            driver: "acp",
            attempt: route.attempt,
            root_node: route.root,
        },
        adapter,
        InterruptRecords {
            app_thread: &app,
            provider_thread: &provider,
            provider_turn: &turn,
            live_session: live.provider_session(),
        },
    )
    .map_err(|_| conflict())?;
    tx.commit().map_err(|_| conflict())?;
    Ok(CheckedAcpStop { live, payload })
}

fn record(db: &Connection, statement: &str, params: impl Params) -> Stored<Value> {
    let body = db
        .query_row(statement, params, |row| row.get::<_, String>(0))
        .map_err(|_| conflict())?;
    serde_json::from_str(&body).map_err(|_| conflict())
}

fn require_first_generation(claim: &InterruptDeliveryClaim<'_>) -> Stored<()> {
    if claim.claim_attempt_count != 1 {
        return Err(conflict());
    }
    Ok(())
}

fn require_native_session(
    native: &str,
    provider: &Value,
    turn: &Value,
    attempt: &Value,
) -> Stored<()> {
    if native.is_empty()
        || native.len() > 4096
        || native.trim() != native
        || native.chars().any(char::is_control)
        || provider["nativeThreadRef"]["nativeId"].as_str() != Some(native)
        || turn["nativeThreadRef"]["nativeId"].as_str() != Some(native)
        || attempt["nativeThreadId"].as_str() != Some(native)
    {
        return Err(conflict());
    }
    Ok(())
}

fn conflict() -> StoreError {
    StoreError("bound ACP interrupt delivery conflict".into())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::services::orch_engine::ids::EffectId;

    #[test]
    fn ambiguous_retries_are_never_authorized_against_a_live_session() {
        let effect = EffectId::new("interrupt");
        for claim_attempt_count in [0, 1, 2, u32::MAX] {
            let claim = InterruptDeliveryClaim {
                effect: &effect,
                worker_id: "owner",
                claim_attempt_count,
            };
            assert_eq!(
                require_first_generation(&claim).is_ok(),
                claim_attempt_count == 1
            );
        }
    }

    #[test]
    fn routed_native_session_must_match_all_three_projected_identities() {
        let provider = json!({"nativeThreadRef":{"nativeId":"native"}});
        let mut turn = provider.clone();
        let mut attempt = json!({"nativeThreadId":"native"});
        assert!(require_native_session("native", &provider, &turn, &attempt).is_ok());
        assert!(require_native_session("other", &provider, &turn, &attempt).is_err());

        attempt["nativeThreadId"] = Value::Null;
        assert!(require_native_session("native", &provider, &turn, &attempt).is_err());
        attempt["nativeThreadId"] = json!("native");
        turn["nativeThreadRef"]["nativeId"] = json!("other");
        assert!(require_native_session("native", &provider, &turn, &attempt).is_err());
    }
}
