//! SQLite implementation of the original EffectOutbox lease protocol.
//!
//! The caller supplies a connection to an already prepared statev2 database.
//! Never migrate it from here, and reconcile only at exclusive server startup.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::types::Type;
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, named_params, params,
};
use serde::Deserialize;
use tokio::sync::watch;

use super::effect::{EffectKind, EffectRequest, EffectStatus, PendingEffect, kinds};
use super::errors::StoreError;
use super::ids::{CommandId, EffectId, MessageId, RunId, ThreadId, Timestamp};
use super::outbox::{
    ClaimRequest, EffectRow, Outbox, PRUNE_BATCH_SIZE, Reconciled, SETTLED_EFFECT_RETENTION_SECS,
};
use super::store::{BoxFut, Stored};

const ROW_COLUMNS: &str = "effect_id, command_id, thread_id, effect_type, payload_json, status,     attempt_count, available_at, lease_owner, created_at, updated_at, completed_at, last_error";
const CANDIDATE: &str = "
candidate.status = 'pending'
AND (:now IS NULL OR candidate.available_at <= :now)
AND (NOT :exclude OR candidate.effect_type != 'provider-runtime.continue')
AND NOT EXISTS (
    SELECT 1 FROM orchestration_v2_effect_outbox AS active
    WHERE active.thread_id = candidate.thread_id
      AND (active.status = 'running' OR (
          active.status = 'pending' AND active.rowid < candidate.rowid
          AND (NOT :exclude OR active.effect_type != 'provider-runtime.continue')))
      AND ((candidate.effect_type = 'thread-title.generate') =
           (active.effect_type = 'thread-title.generate'))
      AND NOT (candidate.effect_type = 'provider-thread.rollback'
        AND active.effect_type = 'checkpoint.capture'
        AND (CASE WHEN json_valid(candidate.payload_json)
             THEN COALESCE(json_extract(candidate.payload_json, '$.restoreFiles'), 1)
             ELSE 1 END) = 0)
)
AND (:kinds IS NULL OR candidate.effect_type IN (SELECT value FROM json_each(:kinds)))
AND (:titles IS NULL OR candidate.effect_type != 'thread-title.generate' OR (
    SELECT COUNT(*) FROM orchestration_v2_effect_outbox AS title
    WHERE title.status = 'running' AND title.effect_type = 'thread-title.generate') < :titles)
";
const PROCESS_LOST: &str =
    "Cancelled because the server process ended before the effect completed.";
const REQUEUED: &str = "Requeued after the previous server process ended.";
// Local changes wake waiters immediately. The bounded fallback also sees changes
// committed by other SQLite connections without a shared in-memory signal bus.
const EXTERNAL_CHANGE_POLL: Duration = Duration::from_millis(250);
const SCOPED_SCOPE: &str = "
candidate.effect_id=:effect
AND candidate.command_id=:command
AND candidate.thread_id=:thread
AND candidate.effect_type=:kind";
const FRESH_CANDIDATE: &str = "
AND typeof(candidate.attempt_count) = 'integer'
AND candidate.attempt_count = 0
AND candidate.lease_owner IS NULL
AND candidate.lease_expires_at IS NULL
AND candidate.completed_at IS NULL
AND candidate.last_error IS NULL
AND candidate.updated_at = candidate.created_at";

#[derive(Clone, Copy)]
enum ScopedKind {
    Start,
    Interrupt,
    Steer,
}

impl ScopedKind {
    const fn tag(self) -> &'static str {
        match self {
            Self::Start => "provider-turn.start",
            Self::Interrupt => "provider-turn.interrupt",
            Self::Steer => "provider-turn.steer",
        }
    }

    const fn payload_limit(self) -> usize {
        match self {
            Self::Start => 32 * 1024,
            Self::Interrupt | Self::Steer => 80 * 1024,
        }
    }

    const fn operation(self) -> &'static str {
        match self {
            Self::Start => "scoped start claim",
            Self::Interrupt => "scoped interrupt claim",
            Self::Steer => "scoped steer claim",
        }
    }

    fn validate_request(self, raw: &str, effect_id: &EffectId, command_id: &CommandId) -> bool {
        match self {
            Self::Start => serde_json::from_str::<ScopedStartRequest<'_>>(raw)
                .is_ok_and(|start| start.kind == self.tag() && scoped_entity(&start.run_id)),
            Self::Steer => serde_json::from_str::<ScopedSteerRequest<'_>>(raw).is_ok_and(|steer| {
                steer.kind == self.tag()
                    && [
                        steer.provider_session_id.as_ref(),
                        steer.provider_thread_id.as_ref(),
                        steer.provider_turn_id.as_ref(),
                        steer.message_id.as_ref(),
                    ]
                    .into_iter()
                    .all(scoped_entity)
                    && effect_id.as_str()
                        == format!(
                            "effect:{command_id}:provider-turn.steer:{}",
                            steer.provider_turn_id
                        )
            }),
            Self::Interrupt => {
                serde_json::from_str::<ScopedInterruptRequest<'_>>(raw).is_ok_and(|stop| {
                    stop.kind == self.tag()
                        && [
                            stop.provider_session_id.as_ref(),
                            stop.provider_thread_id.as_ref(),
                            stop.provider_turn_id.as_ref(),
                        ]
                        .into_iter()
                        .all(scoped_entity)
                        && effect_id.as_str()
                            == format!(
                                "effect:{}:provider-turn.interrupt:{}",
                                command_id.as_str(),
                                stop.provider_turn_id
                            )
                })
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopedStartRequest<'a> {
    #[serde(borrow, rename = "type")]
    kind: std::borrow::Cow<'a, str>,
    #[serde(borrow, rename = "runId")]
    run_id: std::borrow::Cow<'a, str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScopedInterruptRequest<'a> {
    #[serde(borrow, rename = "type")]
    kind: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_session_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_thread_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_turn_id: std::borrow::Cow<'a, str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ScopedSteerRequest<'a> {
    #[serde(borrow, rename = "type")]
    kind: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_session_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_thread_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    provider_turn_id: std::borrow::Cow<'a, str>,
    #[serde(borrow)]
    message_id: std::borrow::Cow<'a, str>,
    #[serde(rename = "steerFollowUpAfterRunOrdinal")]
    _after_ordinal: Option<u64>,
    #[serde(rename = "modelSelection")]
    _model_selection: Option<serde_json::Map<String, serde_json::Value>>,
}

struct ScopedClaim<'a> {
    request: &'a ClaimRequest,
    effect_id: &'a EffectId,
    command_id: &'a CommandId,
    thread_id: &'a ThreadId,
    kind: ScopedKind,
    fresh_run: Option<&'a RunId>,
}

impl ScopedClaim<'_> {
    fn failure(&self) -> StoreError {
        StoreError(format!("outbox {} failed", self.kind.operation()))
    }

    fn validate(&self) -> Stored<()> {
        let Self {
            request,
            effect_id,
            command_id,
            thread_id,
            fresh_run,
            ..
        } = *self;
        if ![
            request.worker_id.as_str(),
            effect_id.as_str(),
            command_id.as_str(),
            thread_id.as_str(),
        ]
        .into_iter()
        .all(scoped_entity)
            || fresh_run.is_some_and(|run| {
                !scoped_entity(run.as_str())
                    || effect_id.as_str()
                        != format!("effect:{command_id}:provider-turn.start:{run}")
            })
        {
            return Err(self.failure());
        }
        Ok(())
    }

    fn claim_in(&self, tx: &Transaction<'_>, now: &str) -> rusqlite::Result<Option<EffectRow>> {
        let Self {
            request,
            effect_id,
            command_id,
            thread_id,
            kind,
            fresh_run,
        } = *self;
        let fresh = fresh_run.is_some();
        let candidate_guard = if fresh { FRESH_CANDIDATE } else { "" };
        let leased_guard = if fresh {
            "AND lease_expires_at IS NULL"
        } else {
            ""
        };
        let changed = tx.execute(
            &format!(
                "UPDATE orchestration_v2_effect_outbox
                 SET status='running',
                     attempt_count=CASE WHEN typeof(attempt_count)='integer'
                         AND attempt_count BETWEEN 0 AND 4294967294
                         THEN attempt_count+1 END,
                     lease_owner=:worker, lease_expires_at=NULL,
                     updated_at=:now, last_error=NULL
                 WHERE status='pending' AND effect_id=(
                     SELECT candidate.effect_id
                     FROM orchestration_v2_effect_outbox AS candidate
                     WHERE {SCOPED_SCOPE} AND {CANDIDATE} {candidate_guard})"
            ),
            named_params! {
                ":worker": request.worker_id, ":now": now,
                ":effect": effect_id.as_str(), ":command": command_id.as_str(),
                ":thread": thread_id.as_str(),
                ":kind": kind.tag(),
                ":exclude": request.exclude_restart_continuations,
                ":titles": request.max_running_title_generations,
            },
        )?;
        let answer = if changed == 0 {
            None
        } else {
            let row = tx.query_row(
                &format!(
                    "SELECT {ROW_COLUMNS} FROM orchestration_v2_effect_outbox
                     WHERE effect_id=?1 AND typeof(payload_json)='text'
                       AND octet_length(payload_json)<=?2 {leased_guard}"
                ),
                params![effect_id.as_str(), kind.payload_limit()],
                |row| {
                    // The passive delivery fences recognize only
                    // the exact duplicate-free request shapes.
                    let raw = row
                        .get_ref(4)?
                        .as_str()
                        .map_err(|_| invalid(4, "invalid scoped effect request"))?;
                    if !kind.validate_request(raw, effect_id, command_id) {
                        return Err(invalid(4, "invalid scoped effect request"));
                    }
                    let effect = decode(row)?;
                    if fresh_run.is_some_and(|run| {
                        effect
                            .request
                            .arguments
                            .get("runId")
                            .and_then(|id| id.as_str())
                            != Some(run.as_str())
                    }) {
                        return Err(invalid(4, "wrong scoped Start run"));
                    }
                    Ok(effect)
                },
            )?;
            if &row.id != effect_id
                || &row.command_id != command_id
                || &row.thread_id != thread_id
                || row.status != EffectStatus::Running
                || row.attempt_count == 0
                || (fresh && (row.attempt_count != 1 || row.updated_at.as_str() != now))
                || row.lease_owner.as_deref() != Some(request.worker_id.as_str())
                || row.completed_at.is_some()
                || row.last_error.is_some()
            {
                return Err(invalid(5, "invalid scoped effect lease"));
            }
            parse_at(row.available_at.as_str())?;
            parse_at(row.created_at.as_str())?;
            parse_at(row.updated_at.as_str())?;
            Some(row)
        };
        Ok(answer)
    }
}

#[derive(Clone)]
pub struct SqliteOutbox {
    connection: Arc<Mutex<Connection>>,
    clock: Arc<dyn Fn() -> jiff::Timestamp + Send + Sync>,
    changes: watch::Sender<()>,
    cancelled: Arc<Mutex<HashMap<EffectId, bool>>>,
}

impl SqliteOutbox {
    pub fn new(connection: Connection) -> Self {
        Self::with_clock(connection, jiff::Timestamp::now)
    }

    /// Allows deterministic lease, retry and retention tests without sleeping.
    pub fn with_clock(
        connection: Connection,
        clock: impl Fn() -> jiff::Timestamp + Send + Sync + 'static,
    ) -> Self {
        let (changes, _) = watch::channel(());
        Self {
            connection: Arc::new(Mutex::new(connection)),
            clock: Arc::new(clock),
            changes,
            cancelled: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn sql<T: Send + 'static>(
        &self,
        operation: &'static str,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Stored<T> {
        let connection = Arc::clone(&self.connection);
        tokio::task::spawn_blocking(move || {
            let mut connection = connection
                .lock()
                .map_err(|_| StoreError(format!("outbox {operation}: connection lock poisoned")))?;
            f(&mut connection).map_err(|error| StoreError(format!("outbox {operation}: {error}")))
        })
        .await
        .map_err(|error| StoreError(format!("outbox {operation}: {error}")))?
    }

    pub fn notify_committed(&self) {
        self.changes.send_replace(());
    }

    /// Claim only the caller's exact ordinary start effect, while respecting
    /// the usual same-thread queue and availability rules. A malformed exact
    /// candidate rolls back this claim instead of quarantining or trying another.
    /// Acquiring a lease does not validate or deliver the projected turn.
    pub async fn claim_scoped_start(
        &self,
        request: &ClaimRequest,
        effect_id: &EffectId,
        command_id: &CommandId,
        thread_id: &ThreadId,
    ) -> Stored<Option<EffectRow>> {
        self.claim_scoped(
            request,
            effect_id,
            command_id,
            thread_id,
            ScopedKind::Start,
            None,
        )
        .await
    }

    /// Acquire generation one for a process-bound Start that must never be
    /// taken a second time, even if a prior attempt was requeued. The
    /// caller must still prove current run and live-session ownership before
    /// delivering the Start to its provider.
    pub async fn claim_fresh_scoped_start(
        &self,
        request: &ClaimRequest,
        effect_id: &EffectId,
        command_id: &CommandId,
        thread_id: &ThreadId,
        run_id: &RunId,
    ) -> Stored<Option<EffectRow>> {
        self.claim_scoped(
            request,
            effect_id,
            command_id,
            thread_id,
            ScopedKind::Start,
            Some(run_id),
        )
        .await
    }

    /// Claim only the specified ordinary Active Interrupt effect, using the
    /// same queue ordering as an ordinary effect. This validates the kind and
    /// effect identity, not ownership of the current live provider turn. The
    /// caller must apply the separate claimed-interrupt delivery fence.
    pub async fn claim_scoped_interrupt(
        &self,
        request: &ClaimRequest,
        effect_id: &EffectId,
        command_id: &CommandId,
        thread_id: &ThreadId,
    ) -> Stored<Option<EffectRow>> {
        self.claim_scoped(
            request,
            effect_id,
            command_id,
            thread_id,
            ScopedKind::Interrupt,
            None,
        )
        .await
    }

    /// The caller rechecks the message and active turn before adapter delivery.
    pub(super) async fn claim_scoped_steer(
        &self,
        request: &ClaimRequest,
        effect_id: &EffectId,
        command_id: &CommandId,
        thread_id: &ThreadId,
    ) -> Stored<Option<EffectRow>> {
        self.claim_scoped(
            request,
            effect_id,
            command_id,
            thread_id,
            ScopedKind::Steer,
            None,
        )
        .await
    }

    async fn claim_scoped(
        &self,
        request: &ClaimRequest,
        effect_id: &EffectId,
        command_id: &CommandId,
        thread_id: &ThreadId,
        kind: ScopedKind,
        fresh_run: Option<&RunId>,
    ) -> Stored<Option<EffectRow>> {
        let scope = ScopedClaim {
            request,
            effect_id,
            command_id,
            thread_id,
            kind,
            fresh_run,
        };
        scope.validate()?;
        let request = request.clone();
        let effect_id = effect_id.clone();
        let command_id = command_id.clone();
        let thread_id = thread_id.clone();
        let fresh_run = fresh_run.cloned();
        let now = stamp((self.clock)());
        let answer = self
            .sql(kind.operation(), move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let scope = ScopedClaim {
                    request: &request,
                    effect_id: &effect_id,
                    command_id: &command_id,
                    thread_id: &thread_id,
                    kind,
                    fresh_run: fresh_run.as_ref(),
                };
                let answer = scope.claim_in(&tx, &now)?;
                tx.commit()?;
                Ok(answer)
            })
            .await
            .map_err(|_| scope.failure())?;
        self.record_scoped_claim(&answer);
        Ok(answer)
    }

    /// Claim exactly one selected Interrupt on the origin Store connection.
    /// `pending_generation` is the attempt count before the lease is acquired.
    /// The synchronous, read-only verifier is trusted owner-supplied code, never
    /// user-controlled. It runs only for an eligible exact candidate of the
    /// expected generation, on the same immediate transaction as the update.
    /// The second verifier sees the exact provisional leased row. Either
    /// rejection leaves the original pending lease unchanged.
    #[allow(dead_code, clippy::too_many_arguments)] // Reserved for the private selected Stop owner.
    pub(crate) fn claim_scoped_interrupt_verified(
        &self,
        origin: &Connection,
        request: &ClaimRequest,
        effect_id: &EffectId,
        command_id: &CommandId,
        thread_id: &ThreadId,
        pending_generation: u32,
        verify: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<bool>,
        verify_claim: impl FnOnce(&Transaction<'_>, &EffectRow) -> rusqlite::Result<bool>,
    ) -> Stored<Option<EffectRow>> {
        let scope = ScopedClaim {
            request,
            effect_id,
            command_id,
            thread_id,
            kind: ScopedKind::Interrupt,
            fresh_run: None,
        };
        scope.validate()?;
        let now = stamp((self.clock)());
        let next_generation = pending_generation
            .checked_add(1)
            .ok_or_else(|| scope.failure())?;
        let answer = (|| {
            // The origin Store exposes a shared connection reference. This
            // constructor rejects nested transactions at runtime.
            let tx = Transaction::new_unchecked(origin, TransactionBehavior::Immediate)?;
            let eligible = tx
                .query_row(
                    &format!(
                    "SELECT candidate.attempt_count FROM orchestration_v2_effect_outbox AS candidate
                     WHERE {SCOPED_SCOPE} AND {CANDIDATE}"
                ),
                    named_params! {
                        ":now": now,
                        ":effect": effect_id.as_str(), ":command": command_id.as_str(),
                        ":thread": thread_id.as_str(), ":kind": scope.kind.tag(),
                        ":exclude": request.exclude_restart_continuations,
                        ":titles": request.max_running_title_generations,
                    },
                    |row| row.get::<_, u32>(0),
                )
                .optional()?;
            if eligible != Some(pending_generation) || !verify(&tx)? {
                return Ok(None);
            }
            let answer = scope.claim_in(&tx, &now)?;
            let Some(claimed) = answer
                .as_ref()
                .filter(|row| row.attempt_count == next_generation)
            else {
                return Err(invalid(6, "wrong scoped Interrupt generation"));
            };
            if !verify_claim(&tx, claimed)? {
                return Ok(None);
            }
            tx.commit()?;
            Ok(answer)
        })()
        .map_err(|_: rusqlite::Error| scope.failure())?;
        self.record_scoped_claim(&answer);
        Ok(answer)
    }

    fn record_scoped_claim(&self, answer: &Option<EffectRow>) {
        if let Some(row) = answer
            && let Ok(mut ids) = self.cancelled.lock()
        {
            ids.insert(row.id.clone(), false);
        }
    }

    /// Settles a row nobody holds as failed, for an effect this server can
    /// never run, so it stops holding back the later effects of its thread.
    pub async fn fail_pending(&self, id: &EffectId, error: &str) -> Stored<bool> {
        let id = id.clone();
        let error = error.to_owned();
        let now = stamp((self.clock)());
        let changed = self
            .sql("fail pending", move |db| {
                let changed = db.execute(
                    "UPDATE orchestration_v2_effect_outbox
                     SET status='failed', lease_owner=NULL, lease_expires_at=NULL,
                         updated_at=?1, completed_at=?1, last_error=?2
                     WHERE effect_id=?3 AND status='pending'",
                    params![now, error, id.as_str()],
                )?;
                Ok(changed == 1)
            })
            .await?;
        if changed {
            self.notify_committed();
        }
        Ok(changed)
    }

    /// Insert effects on the caller's transaction, but never notify before a commit.
    /// Accepts a transaction-dereferenced connection so the store can write its
    /// receipt, events, projection and effects in one SQLite transaction.
    pub fn enqueue_in(
        conn: &Connection,
        effects: &[PendingEffect],
        now: jiff::Timestamp,
    ) -> rusqlite::Result<()> {
        let now = stamp(now);
        let mut stmt = conn.prepare_cached(
            "INSERT INTO orchestration_v2_effect_outbox
             (effect_id, command_id, thread_id, effect_type, payload_json, status, attempt_count,
              available_at, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0, ?6, ?7, ?7)
             ON CONFLICT(effect_id) DO NOTHING",
        )?;
        for e in effects {
            let available = match &e.available_at {
                Some(at) => stamp(parse_at(at.as_str())?),
                None => now.clone(),
            };
            stmt.execute(params![
                e.id.as_str(),
                e.command_id.as_str(),
                e.thread_id.as_str(),
                e.request.kind.as_str(),
                e.request.to_wire().to_string(),
                available,
                now,
            ])?;
        }
        Ok(())
    }

    /// Cancel on the caller's transaction. Signal only after that transaction commits.
    pub fn cancel_in(
        conn: &Connection,
        thread: &ThreadId,
        kinds: &[EffectKind],
        reason: &str,
        now: jiff::Timestamp,
    ) -> rusqlite::Result<Vec<EffectId>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let query = "UPDATE orchestration_v2_effect_outbox
             SET status='cancelled', lease_owner=NULL, lease_expires_at=NULL,
                 completed_at=?1, updated_at=?1, last_error=?2
             WHERE thread_id=?3 AND status IN ('pending','running')
               AND effect_type IN (SELECT value FROM json_each(?4)) RETURNING effect_id";
        let tags = serde_json::json!(kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>());
        let mut stmt = conn.prepare_cached(query)?;
        stmt.query_map(
            params![stamp(now), reason, thread.as_str(), tags.to_string()],
            |r| r.get::<_, String>(0).map(EffectId::new),
        )?
        .collect()
    }

    async fn settle(
        &self,
        id: &EffectId,
        worker: &str,
        status: EffectStatus,
        error: Option<&str>,
        delay_ms: u64,
    ) -> Stored<bool> {
        let id = id.clone();
        let worker = worker.to_owned();
        let error = error.map(str::to_owned);
        let now = (self.clock)();
        let available = if status == EffectStatus::Pending {
            let ms = i64::try_from(delay_ms)
                .map_err(|_| StoreError("outbox retry: delay overflow".into()))?;
            Some(stamp(
                now.checked_add(jiff::SignedDuration::from_millis(ms))
                    .map_err(|error| StoreError(format!("outbox retry: {error}")))?,
            ))
        } else {
            None
        };
        let effect_id = id.clone();
        let changed = self
            .sql("settle", move |db| {
                let now = stamp(now);
                let completed = (status != EffectStatus::Pending).then_some(now.as_str());
                let n = db.execute(
                    "UPDATE orchestration_v2_effect_outbox
                     SET status=?1, available_at=COALESCE(?2, available_at), lease_owner=NULL,
                         lease_expires_at=NULL, updated_at=?3, completed_at=?4, last_error=?5
                     WHERE effect_id=?6 AND status='running' AND lease_owner=?7",
                    params![
                        status.as_str(),
                        available,
                        now,
                        completed,
                        error,
                        id.as_str(),
                        worker
                    ],
                )?;
                Ok(n == 1)
            })
            .await?;
        if changed {
            self.clear_cancellation(&effect_id).await;
            self.notify_committed();
        }
        Ok(changed)
    }
}

fn stamp(at: jiff::Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn scoped_entity(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 4096
        && text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == text
        && !text.chars().any(char::is_control)
}

fn invalid(column: usize, detail: impl Into<String>) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        column,
        Type::Text,
        std::io::Error::new(std::io::ErrorKind::InvalidData, detail.into()).into(),
    )
}

fn parse_at(at: &str) -> rusqlite::Result<jiff::Timestamp> {
    at.parse()
        .map_err(|_| invalid(7, "invalid outbox timestamp"))
}

fn decode(row: &Row<'_>) -> rusqlite::Result<EffectRow> {
    let payload: serde_json::Value = serde_json::from_str(&row.get::<_, String>(4)?)
        .map_err(|_| invalid(4, "invalid outbox effect JSON"))?;
    let request =
        EffectRequest::decode(&payload).map_err(|_| invalid(4, "unknown outbox effect request"))?;
    if request.kind.as_str() != row.get::<_, String>(3)? {
        return Err(invalid(3, "effect kind and payload disagree"));
    }
    let status = EffectStatus::parse(&row.get::<_, String>(5)?)
        .ok_or_else(|| invalid(5, "invalid outbox state"))?;
    Ok(EffectRow {
        id: EffectId::new(row.get::<_, String>(0)?),
        command_id: CommandId::new(row.get::<_, String>(1)?),
        thread_id: ThreadId::new(row.get::<_, String>(2)?),
        request,
        status,
        attempt_count: row.get(6)?,
        available_at: Timestamp::new(row.get::<_, String>(7)?),
        lease_owner: row.get(8)?,
        created_at: Timestamp::new(row.get::<_, String>(9)?),
        updated_at: Timestamp::new(row.get::<_, String>(10)?),
        completed_at: row.get::<_, Option<String>>(11)?.map(Timestamp::new),
        last_error: row.get(12)?,
    })
}

impl Outbox for SqliteOutbox {
    fn enqueue<'a>(&'a self, effects: &'a [PendingEffect]) -> BoxFut<'a, Stored<()>> {
        Box::pin(async move {
            let effects = effects.to_vec();
            let now = (self.clock)();
            self.sql("enqueue", move |db| {
                let tx = db.transaction()?;
                Self::enqueue_in(&tx, &effects, now)?;
                tx.commit()
            })
            .await?;
            self.notify_committed();
            Ok(())
        })
    }

    fn get<'a>(&'a self, id: &'a EffectId) -> BoxFut<'a, Stored<Option<EffectRow>>> {
        Box::pin(async move {
            let id = id.clone();
            self.sql("get", move |db| {
                db.query_row(
                    &format!("SELECT {ROW_COLUMNS} FROM orchestration_v2_effect_outbox WHERE effect_id=?1"),
                    [id.as_str()], decode,
                ).optional()
            }).await
        })
    }

    fn list_by_command_id<'a>(&'a self, id: &'a CommandId) -> BoxFut<'a, Stored<Vec<EffectRow>>> {
        Box::pin(async move {
            let id = id.clone();
            self.sql("list", move |db| {
                let mut stmt = db.prepare_cached(&format!(
                    "SELECT {ROW_COLUMNS} FROM orchestration_v2_effect_outbox WHERE command_id=?1
                     ORDER BY created_at, effect_id"
                ))?;
                stmt.query_map([id.as_str()], decode)?.collect()
            })
            .await
        })
    }

    fn has_unsettled_checkpoint_capture<'a>(
        &'a self,
        thread: &'a ThreadId,
    ) -> BoxFut<'a, Stored<bool>> {
        Box::pin(async move {
            let thread = thread.clone();
            self.sql("checkpoint pending", move |db| {
                db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
                    WHERE thread_id=?1 AND status IN ('pending','running') AND effect_type='checkpoint.capture')",
                    [thread.as_str()], |row| row.get(0))
            }).await
        })
    }

    fn first_steer<'a>(
        &'a self,
        thread: &'a ThreadId,
        message: &'a MessageId,
    ) -> BoxFut<'a, Stored<Option<EffectRow>>> {
        Box::pin(async move {
            let thread = thread.clone();
            let message = message.clone();
            self.sql("first steer", move |db| {
                db.query_row(&format!("SELECT {ROW_COLUMNS} FROM orchestration_v2_effect_outbox
                    WHERE thread_id=?1 AND effect_type='provider-turn.steer'
                      AND (CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.messageId') END)=?2
                    ORDER BY rowid LIMIT 1"), params![thread.as_str(), message.as_str()], decode).optional()
            }).await
        })
    }

    fn cancel_unsettled<'a>(
        &'a self,
        thread: &'a ThreadId,
        kinds: &'a [EffectKind],
        reason: &'a str,
    ) -> BoxFut<'a, Stored<Vec<EffectId>>> {
        Box::pin(async move {
            let thread = thread.clone();
            let kinds = kinds.to_vec();
            let reason = reason.to_owned();
            let now = (self.clock)();
            let ids = self
                .sql("cancel", move |db| {
                    Self::cancel_in(db, &thread, &kinds, &reason, now)
                })
                .await?;
            self.signal_cancellations(&ids).await;
            Ok(ids)
        })
    }

    fn signal_cancellations<'a>(&'a self, ids: &'a [EffectId]) -> BoxFut<'a, ()> {
        Box::pin(async move {
            if !ids.is_empty() {
                if let Ok(mut cancelled) = self.cancelled.lock() {
                    for id in ids {
                        if let Some(flag) = cancelled.get_mut(id) {
                            *flag = true;
                        }
                    }
                }
                self.notify_committed();
            }
        })
    }

    fn await_cancellation<'a>(&'a self, id: &'a EffectId) -> BoxFut<'a, ()> {
        Box::pin(async move {
            let mut changes = self.changes.subscribe();
            loop {
                if self
                    .cancelled
                    .lock()
                    .is_ok_and(|ids| ids.get(id) == Some(&true))
                {
                    return;
                }
                match self.get(id).await {
                    Ok(Some(row)) if row.status.unsettled() => {}
                    // A worker must not execute when its row is gone, settled, or unreadable.
                    _ => return,
                }
                let _ = tokio::time::timeout(EXTERNAL_CHANGE_POLL, changes.changed()).await;
            }
        })
    }

    fn clear_cancellation<'a>(&'a self, id: &'a EffectId) -> BoxFut<'a, ()> {
        Box::pin(async move {
            if let Ok(mut ids) = self.cancelled.lock() {
                ids.remove(id);
            }
        })
    }

    fn await_settled<'a>(&'a self, id: &'a EffectId) -> BoxFut<'a, Stored<()>> {
        Box::pin(async move {
            let mut changes = self.changes.subscribe();
            while self
                .get(id)
                .await?
                .is_some_and(|row| row.status.unsettled())
            {
                let _ = tokio::time::timeout(EXTERNAL_CHANGE_POLL, changes.changed()).await;
            }
            Ok(())
        })
    }

    fn reconcile_after_process_loss(&self) -> BoxFut<'_, Stored<Reconciled>> {
        Box::pin(async move {
            let now = stamp((self.clock)());
            let answer = self
                .sql("process loss", move |db| {
                    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                    let mut answer = Reconciled::default();
                    for kind in kinds() {
                        if kind.replay_safe() {
                            answer.requeued += tx.execute(
                                "UPDATE orchestration_v2_effect_outbox
                            SET status='pending', lease_owner=NULL, lease_expires_at=NULL,
                                available_at=?1, updated_at=?1, last_error=?2
                            WHERE status='running' AND effect_type=?3",
                                params![now, REQUEUED, kind.as_str()],
                            )?;
                        } else {
                            answer.cancelled += tx.execute(
                                "UPDATE orchestration_v2_effect_outbox
                            SET status='cancelled', lease_owner=NULL, lease_expires_at=NULL,
                                completed_at=?1, updated_at=?1, last_error=?2
                            WHERE status IN ('pending','running') AND effect_type=?3",
                                params![now, PROCESS_LOST, kind.as_str()],
                            )?;
                        }
                    }
                    tx.commit()?;
                    Ok(answer)
                })
                .await?;
            self.notify_committed();
            Ok(answer)
        })
    }

    fn claim_next<'a>(
        &'a self,
        request: &'a ClaimRequest,
    ) -> BoxFut<'a, Stored<Option<EffectRow>>> {
        Box::pin(async move {
            if request.worker_id.trim().is_empty() {
                return Err(StoreError("outbox claim: worker identity is empty".into()));
            }
            let request = request.clone();
            let now = stamp((self.clock)());
            let (answer, quarantined) = self.sql("claim", move |db| {
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let mut quarantined = false;
                let query = format!("UPDATE orchestration_v2_effect_outbox
                    SET status='running', attempt_count=attempt_count+1,
                        lease_owner=:worker, lease_expires_at=NULL, updated_at=:now, last_error=NULL
                    WHERE status='pending' AND effect_id=(
                        SELECT candidate.effect_id FROM orchestration_v2_effect_outbox AS candidate
                        WHERE {CANDIDATE}
                        ORDER BY candidate.available_at, candidate.created_at, candidate.effect_id LIMIT 1)
                    RETURNING effect_id");
                let answer = loop {
                    let id = tx.query_row(&query, named_params! {
                        ":worker":request.worker_id, ":now":now,
                        ":exclude":request.exclude_restart_continuations,
                        ":titles":request.max_running_title_generations,
                        ":kinds":request.only_kinds.as_ref().map(|kinds| {
                            serde_json::Value::from(
                                kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),
                            )
                            .to_string()
                        }),
                    }, |row| row.get::<_, String>(0)).optional()?;
                    let Some(id) = id else {break None;};
                    let decoded = tx.query_row(
                        &format!("SELECT {ROW_COLUMNS} FROM orchestration_v2_effect_outbox WHERE effect_id=?1"),
                        [&id], decode,
                    );
                    match decoded {
                        Ok(decoded) => break Some(decoded),
                        Err(rusqlite::Error::FromSqlConversionFailure(..)
                            | rusqlite::Error::IntegralValueOutOfRange(..)
                            | rusqlite::Error::InvalidColumnType(..)) => {
                            quarantined = true;
                            tx.execute("UPDATE orchestration_v2_effect_outbox
                                SET status='failed', lease_owner=NULL, lease_expires_at=NULL,
                                    completed_at=?1, updated_at=?1, last_error='This server build cannot decode the effect.'
                                WHERE effect_id=?2 AND status='running' AND lease_owner=?3",
                                params![now,id,request.worker_id])?;
                        }
                        Err(other) => return Err(other),
                    }
                };
                tx.commit()?;
                Ok((answer, quarantined))
            }).await?;
            if let Some(row) = &answer
                && let Ok(mut ids) = self.cancelled.lock()
            {
                ids.insert(row.id.clone(), false);
            }
            if quarantined {
                self.notify_committed();
            }
            Ok(answer)
        })
    }

    fn next_claimable_at(
        &self,
        max_running_title_generations: Option<u32>,
    ) -> BoxFut<'_, Stored<Option<Timestamp>>> {
        Box::pin(async move {
            self.sql("next claimable", move |db| {
                let at = db.query_row(
                    &format!(
                        "SELECT MIN(candidate.available_at)
                    FROM orchestration_v2_effect_outbox AS candidate WHERE {CANDIDATE}"
                    ),
                    named_params! {":now": Option::<String>::None, ":exclude": false,
                    ":titles": max_running_title_generations},
                    |row| row.get::<_, Option<String>>(0),
                )?;
                at.map(|at| parse_at(&at).map(|value| Timestamp::new(stamp(value))))
                    .transpose()
            })
            .await
        })
    }

    fn succeed<'a>(&'a self, id: &'a EffectId, worker_id: &'a str) -> BoxFut<'a, Stored<bool>> {
        Box::pin(self.settle(id, worker_id, EffectStatus::Succeeded, None, 0))
    }

    fn retry<'a>(
        &'a self,
        id: &'a EffectId,
        worker_id: &'a str,
        error: &'a str,
        delay_ms: u64,
    ) -> BoxFut<'a, Stored<bool>> {
        Box::pin(self.settle(id, worker_id, EffectStatus::Pending, Some(error), delay_ms))
    }

    fn fail<'a>(
        &'a self,
        id: &'a EffectId,
        worker_id: &'a str,
        error: &'a str,
    ) -> BoxFut<'a, Stored<bool>> {
        Box::pin(self.settle(id, worker_id, EffectStatus::Failed, Some(error), 0))
    }

    fn prune_settled(&self) -> BoxFut<'_, Stored<usize>> {
        Box::pin(async move {
            let cutoff = stamp(
                (self.clock)()
                    .checked_sub(jiff::SignedDuration::from_secs(
                        SETTLED_EFFECT_RETENTION_SECS as i64,
                    ))
                    .map_err(|error| StoreError(format!("outbox prune: {error}")))?,
            );
            self.sql("prune", move |db| {
                let mut total = 0;
                loop {
                    let deleted = db.execute("DELETE FROM orchestration_v2_effect_outbox WHERE rowid IN (
                        SELECT rowid FROM orchestration_v2_effect_outbox
                        WHERE status IN ('succeeded','cancelled') AND completed_at < ?1
                          AND NOT (effect_type='provider-runtime.continue' AND EXISTS (
                            SELECT 1 FROM orchestration_v2_projection_runs AS recovery_run
                            WHERE recovery_run.thread_id=orchestration_v2_effect_outbox.thread_id
                              AND recovery_run.status IN ('queued','preparing','starting','running','waiting')
                              AND json_extract(recovery_run.payload_json,'$.restartContinuationOfRunId') =
                                  json_extract(orchestration_v2_effect_outbox.payload_json,'$.sourceRunId')))
                        LIMIT ?2)", params![cutoff, PRUNE_BATCH_SIZE])?;
                    total += deleted;
                    if deleted < PRUNE_BATCH_SIZE { return Ok(total); }
                }
            }).await
        })
    }
}

#[cfg(test)]
mod scoped_interrupt_tests {
    use super::*;
    use crate::services::orchestration::db::{DATABASE_FILE, Store};
    use serde_json::json;

    #[tokio::test]
    async fn scoped_steer_claim_requires_matching_turn_and_unambiguous_message() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let out = SqliteOutbox::new(Connection::open(dir.path().join(DATABASE_FILE)).unwrap());
        let request = ClaimRequest {
            worker_id: "steering-worker".into(),
            ..Default::default()
        };
        let raw = json!({
            "type":"provider-turn.steer", "providerSessionId":"session",
            "providerThreadId":"native", "providerTurnId":"turn",
            "messageId":"prompt", "steerFollowUpAfterRunOrdinal":2
        });
        let target = PendingEffect {
            id: EffectId::new("effect:promote:provider-turn.steer:turn"),
            command_id: CommandId::new("promote"),
            thread_id: ThreadId::new("chat"),
            request: EffectRequest::decode(&raw).unwrap(),
            available_at: None,
        };
        out.enqueue(std::slice::from_ref(&target)).await.unwrap();
        let valid = raw.to_string();
        let claim =
            || out.claim_scoped_steer(&request, &target.id, &target.command_id, &target.thread_id);
        for wire in [
            valid.replace(r#""turn""#, r#""stale""#),
            valid.replacen('{', r#"{"messageId":"other","#, 1),
        ] {
            store
                .connection()
                .execute(
                    "UPDATE orchestration_v2_effect_outbox SET payload_json=?1 WHERE effect_id=?2",
                    [wire.as_str(), target.id.as_str()],
                )
                .unwrap();
            assert!(claim().await.is_err());
            assert_eq!(out.get(&target.id).await.unwrap().unwrap().attempt_count, 0);
        }
        store
            .connection()
            .execute(
                "UPDATE orchestration_v2_effect_outbox SET payload_json=?1 WHERE effect_id=?2",
                [valid.as_str(), target.id.as_str()],
            )
            .unwrap();
        let row = claim().await.unwrap().unwrap();
        assert_eq!(row.request.to_wire(), raw);
        assert_eq!(row.attempt_count, 1);
        assert!(claim().await.unwrap().is_none());
    }

    fn interrupt(command: &str, thread: &str, turn: &str) -> PendingEffect {
        PendingEffect {
            id: EffectId::new(format!("effect:{command}:provider-turn.interrupt:{turn}")),
            command_id: CommandId::new(command),
            thread_id: ThreadId::new(thread),
            request: EffectRequest::decode(&json!({
                "type": "provider-turn.interrupt",
                "providerSessionId": "provider-session",
                "providerThreadId": "provider-thread",
                "providerTurnId": turn
            }))
            .unwrap(),
            available_at: None,
        }
    }

    #[tokio::test]
    async fn verified_interrupt_refusal_keeps_the_exact_lease_and_generation_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let origin = store.connection();
        let out = SqliteOutbox::with_clock(
            Connection::open(dir.path().join(DATABASE_FILE)).unwrap(),
            || "2026-12-08T00:00:00Z".parse().unwrap(),
        );
        let request = ClaimRequest {
            worker_id: "scoped-worker".into(),
            ..Default::default()
        };
        let target = interrupt("stop-target", "thread-target", "turn-target");
        let unrelated = interrupt("stop-unrelated", "thread-unrelated", "turn-unrelated");
        out.enqueue(&[unrelated.clone(), target.clone()])
            .await
            .unwrap();

        let lease = |conn: &Connection, effect: &PendingEffect| {
            conn.query_row(
                "SELECT status, attempt_count, lease_owner, lease_expires_at, updated_at,
                        completed_at, last_error
                 FROM orchestration_v2_effect_outbox WHERE effect_id=?1",
                [effect.id.as_str()],
                |row| {
                    (0..7)
                        .map(|column| row.get::<_, rusqlite::types::Value>(column))
                        .collect::<rusqlite::Result<Vec<_>>>()
                },
            )
            .unwrap()
        };
        let target_before = lease(origin, &target);
        let unrelated_before = lease(origin, &unrelated);
        let refused = out
            .claim_scoped_interrupt_verified(
                origin,
                &request,
                &target.id,
                &target.command_id,
                &target.thread_id,
                0,
                |tx| {
                    assert!(std::ptr::eq(origin, &**tx));
                    assert!(!tx.is_autocommit());
                    assert_eq!(lease(tx, &target), target_before);
                    Ok(false)
                },
                |_, _| panic!("preclaim refusal must not reach the lease verifier"),
            )
            .unwrap();
        assert!(refused.is_none());

        for (command, pending_generation) in [(&unrelated.command_id, 0), (&target.command_id, 1)] {
            assert!(
                out.claim_scoped_interrupt_verified(
                    origin,
                    &request,
                    &target.id,
                    command,
                    &target.thread_id,
                    pending_generation,
                    |_| panic!("wrong scope or generation must not reach the verifier"),
                    |_, _| panic!("wrong scope or generation must not acquire a lease"),
                )
                .unwrap()
                .is_none()
            );
        }
        assert_eq!(lease(origin, &target), target_before);
        assert_eq!(lease(origin, &unrelated), unrelated_before);

        let refused_after_claim = out
            .claim_scoped_interrupt_verified(
                origin,
                &request,
                &target.id,
                &target.command_id,
                &target.thread_id,
                0,
                |_| Ok(true),
                |tx, row| {
                    assert!(std::ptr::eq(origin, &**tx));
                    assert!(!tx.is_autocommit());
                    assert_ne!(lease(tx, &target), target_before);
                    assert_eq!(row.id, target.id);
                    assert_eq!(row.attempt_count, 1);
                    Ok(false)
                },
            )
            .unwrap();
        assert!(refused_after_claim.is_none());
        assert_eq!(lease(origin, &target), target_before);
        assert_eq!(lease(origin, &unrelated), unrelated_before);

        let claimed = out
            .claim_scoped_interrupt_verified(
                origin,
                &request,
                &target.id,
                &target.command_id,
                &target.thread_id,
                0,
                |_| Ok(true),
                |_, pending| Ok(pending.id == target.id && pending.attempt_count == 1),
            )
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, target.id);
        assert_eq!(claimed.status, EffectStatus::Running);
        assert_eq!(claimed.attempt_count, 1);
        assert_eq!(claimed.lease_owner.as_deref(), Some("scoped-worker"));
        assert_eq!(lease(origin, &unrelated), unrelated_before);
    }

    #[tokio::test]
    async fn exact_interrupt_claim_refuses_corruption_without_falling_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let out = SqliteOutbox::new(Connection::open(dir.path().join(DATABASE_FILE)).unwrap());
        let request = ClaimRequest {
            worker_id: "scoped-worker".into(),
            ..Default::default()
        };
        let target = interrupt("stop-target", "thread-target", "turn-target");
        let unrelated = interrupt("stop-unrelated", "thread-unrelated", "turn-unrelated");
        out.enqueue(&[unrelated.clone(), target.clone()])
            .await
            .unwrap();
        assert!(
            out.claim_scoped_interrupt(
                &request,
                &target.id,
                &unrelated.command_id,
                &target.thread_id,
            )
            .await
            .unwrap()
            .is_none()
        );
        assert!(
            out.claim_scoped_start(&request, &target.id, &target.command_id, &target.thread_id,)
                .await
                .unwrap()
                .is_none()
        );

        for invalid_payload in [
            r#"{"type":"provider-turn.interrupt","providerSessionId":"provider-session","providerThreadId":"provider-thread","providerTurnId":"wrong-turn"}"#,
            r#"{"type":"provider-turn.interrupt","providerSessionId":"provider-session","providerThreadId":"provider-thread","providerTurnId":"wrong-turn","providerTurnId":"turn-target"}"#,
        ] {
            store
                .connection()
                .execute(
                    "UPDATE orchestration_v2_effect_outbox SET payload_json=?1 WHERE effect_id=?2",
                    [invalid_payload, target.id.as_str()],
                )
                .unwrap();
            assert!(
                out.claim_scoped_interrupt(
                    &request,
                    &target.id,
                    &target.command_id,
                    &target.thread_id,
                )
                .await
                .is_err()
            );
            for effect in [&target, &unrelated] {
                let row = out.get(&effect.id).await.unwrap().unwrap();
                assert_eq!(row.status, EffectStatus::Pending);
                assert_eq!(row.attempt_count, 0);
                assert_eq!(row.lease_owner, None);
            }
        }
        store
            .connection()
            .execute(
                "UPDATE orchestration_v2_effect_outbox SET payload_json=?1 WHERE effect_id=?2",
                [
                    target.request.to_wire().to_string().as_str(),
                    target.id.as_str(),
                ],
            )
            .unwrap();
        let claimed = out
            .claim_scoped_interrupt(&request, &target.id, &target.command_id, &target.thread_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.status, EffectStatus::Running);
        assert_eq!(claimed.attempt_count, 1);
        assert_eq!(claimed.id, target.id);
        assert_eq!(
            out.get(&unrelated.id).await.unwrap().unwrap().status,
            EffectStatus::Pending
        );
    }
}
