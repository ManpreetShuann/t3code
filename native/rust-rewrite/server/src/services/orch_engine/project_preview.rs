//! Disposable first-send backend for a generated native project preview.
//!
//! A backend owns one private SQLite directory for multiple generated threads.
//! Callers cannot supply a database path. Explicit modes run either the
//! fake adapter or an in-process ACP peer; neither can open a provider process,
//! capture a checkpoint, or edit the catalog.

use std::{sync::Arc, time::Duration};

use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{
    fake::{FakeAdapter, FakeTurnFeed},
    first_send_sqlite::{
        FirstSendOutcome, FirstSendRequest, persist_scoped_first_send,
        read_scoped_first_send_outcome,
    },
    ids::{CommandId, IdAllocator, ProjectId, ProviderTurnId, ThreadId, Timestamp},
    outbox::{ClaimRequest, EffectRow},
    outbox_sqlite::SqliteOutbox,
    provider::{AdapterEvent, ProviderSession},
};
use crate::services::orchestration::db::{DATABASE_FILE, Store};

mod acknowledgement;
mod actor;
mod complete;
mod continuation;
mod continuation_history;
#[cfg(test)]
mod continuation_start_tests;
mod continuation_stop;
#[cfg(test)]
mod continuation_terminal_tests;
#[cfg(test)]
mod continuation_tests;
mod frames;
mod identity;
mod prepare;
mod recovery;
mod seed;
mod shared_projection;
mod start;
#[cfg(test)]
mod start_scope_tests;
mod stop;
#[cfg(test)]
mod wire_continuation_tests;
mod wire_continue_finish;
mod wire_continue_start;
mod wire_continue_stop;
#[cfg(test)]
mod wire_continue_stop_tests;
mod wire_finish;
mod wire_start;

pub use actor::{PreviewActor, PreviewActorStatus, PreviewActorTurn};
pub use identity::PreviewSend;

pub(super) const PREVIEW_INSTANCE: &str = "fixture-project-acp";
pub(super) const PREVIEW_MODEL: &str = "fixture-model";
const GENERATED_TURN_TIMEOUT: Duration = Duration::from_secs(3);

/// Two explicit generated scenarios. Neither represents a live provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreviewFinish {
    Complete,
    Stop,
}

/// One process-bound fake session. Only its originating store and exact
/// admitted Send may settle it; dropping it does not claim terminal state.
pub struct ActivePreviewTurn {
    owner: Uuid,
    thread: ThreadId,
    command: CommandId,
    started_at: Timestamp,
    ordinal: u8,
    session: Arc<dyn ProviderSession>,
    adapter: FakeAdapter,
    frames: tokio::sync::broadcast::Receiver<AdapterEvent>,
    feed: FakeTurnFeed,
    default_finish: Option<PreviewFinish>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum PreviewError {
    Invalid,
    Conflict,
    State,
}

impl std::fmt::Display for PreviewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid generated project send"),
            Self::Conflict => f.write_str("generated project send conflicts with admitted turns"),
            Self::State => {
                f.write_str("generated project preview state unavailable or conflicting")
            }
        }
    }
}

impl std::error::Error for PreviewError {}

pub struct PreviewStore {
    db: Store,
    ack_db: Store,
    outbox: SqliteOutbox,
    directory: tempfile::TempDir,
    owner: Uuid,
}

impl PreviewStore {
    pub fn new() -> Result<Self, PreviewError> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("t3-generated-project-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().map_err(|_| PreviewError::State)?;
        let (db, ack_db, outbox) = Self::open(&directory)?;
        Ok(Self {
            db,
            ack_db,
            outbox,
            directory,
            owner: Uuid::new_v4(),
        })
    }

    fn open(directory: &tempfile::TempDir) -> Result<(Store, Store, SqliteOutbox), PreviewError> {
        let db = Store::open(directory.path()).map_err(|_| PreviewError::State)?;
        // This database is owned by the disposable composer, never opened
        // from a user path. Do not add preview receipts to the shared schema.
        acknowledgement::ensure_table(&db)?;
        let ack_db = Store::open(directory.path()).map_err(|_| PreviewError::State)?;
        // Optional acknowledgement evidence must not wait on a SQLite
        // writer and delay Stop or the normal terminal path.
        ack_db
            .connection()
            .busy_timeout(Duration::ZERO)
            .map_err(|_| PreviewError::State)?;
        let connection = rusqlite::Connection::open(directory.path().join(DATABASE_FILE))
            .map_err(|_| PreviewError::State)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(|_| PreviewError::State)?;
        Ok((db, ack_db, SqliteOutbox::new(connection)))
    }

    /// Reopen the same owned disposable DB. This is a persistence check, not
    /// process recovery: a durable lease or pending intake is not proof a worker lives.
    pub fn reopen(&mut self) -> Result<(), PreviewError> {
        (self.db, self.ack_db, self.outbox) = Self::open(&self.directory)?;
        Ok(())
    }

    /// Explicitly register a generated thread and its synthetic provider
    /// session. No command or provider work is created by registration.
    pub fn register(&self, send: &PreviewSend) -> Result<(), PreviewError> {
        seed::seed(&self.db, send, &now())
    }

    /// True for new first intake, false for an exact existing receipt. An
    /// altered prompt or another command on the same thread is not a retry.
    pub fn admit(&self, send: &PreviewSend) -> Result<bool, PreviewError> {
        seed::require_registered(&self.db, send)?;
        let now = now();
        let template = provider_template(send, &now);
        let model = model();
        let result = persist_scoped_first_send(
            &self.db,
            &ProjectId::new(send.project.to_string()),
            &send.command,
            request(send, &now, &template, &model),
            &mut IdAllocator::random(),
        )
        .map_err(|_| PreviewError::State)?;
        if result.result.committed {
            self.outbox.notify_committed();
        }
        Ok(result.result.committed)
    }

    /// Resolve durable state for this exact request, without creating a row.
    pub fn outcome(&self, send: &PreviewSend) -> Result<Option<FirstSendOutcome>, PreviewError> {
        seed::require_registered(&self.db, send)?;
        let now = now();
        let template = provider_template(send, &now);
        let model = model();
        read_scoped_first_send_outcome(
            &self.db,
            &ProjectId::new(send.project.to_string()),
            &send.command,
            request(send, &now, &template, &model),
        )
        .map_err(|_| PreviewError::State)
    }

    /// Read the first admitted command by its generated project/thread scope.
    /// This checks canonical intake and outcome on one snapshot without a
    /// second history write. Callers needing a finished reply must exclude
    /// Pending and Interrupted rather than expose a partial transcript.
    pub fn recover_first_outcome(
        &self,
        project: Uuid,
        thread: Uuid,
    ) -> Result<Option<(Uuid, FirstSendOutcome)>, PreviewError> {
        Ok(self
            .recover_first(project, thread)?
            .map(|(command, _, outcome)| (command, outcome)))
    }

    fn recover_first(
        &self,
        project: Uuid,
        thread: Uuid,
    ) -> Result<Option<(Uuid, PreviewSend, FirstSendOutcome)>, PreviewError> {
        self.recover_first_with_second(project, thread, None)
    }

    // Only the actor's exact admitted continuation may coexist with the
    // first command. Check both receipts in the same read snapshot and
    // refuse unexpected third or unproved commands.
    fn recover_first_with_second(
        &self,
        project: Uuid,
        thread: Uuid,
        known_second: Option<&PreviewSend>,
    ) -> Result<Option<(Uuid, PreviewSend, FirstSendOutcome)>, PreviewError> {
        let tx = self
            .db
            .connection()
            .unchecked_transaction()
            .map_err(|_| PreviewError::State)?;
        seed::require_scope(&self.db, project, thread)?;
        let recovered = match recovery::recover_send(&self.db, project, thread, known_second)? {
            Some((command, send)) => {
                let outcome = self.outcome(&send)?.ok_or(PreviewError::State)?;
                if let Some(second) = known_second {
                    self.continuation_outcome(&send, second)?
                        .ok_or(PreviewError::State)?;
                }
                Some((command, send, outcome))
            }
            None if known_second.is_none() => None,
            None => return Err(PreviewError::State),
        };
        tx.commit().map_err(|_| PreviewError::State)?;
        Ok(recovered)
    }

    /// Claim only this admitted command's own generated Start. A lease alone
    /// is not permission to call an adapter or evidence of a running turn.
    pub async fn claim_start(
        &self,
        send: &PreviewSend,
        worker: &str,
    ) -> Result<Option<EffectRow>, PreviewError> {
        if self.outcome(send)? != Some(FirstSendOutcome::Pending) {
            return Ok(None);
        }
        self.outbox
            .claim_fresh_scoped_start(
                &ClaimRequest {
                    worker_id: worker.to_owned(),
                    exclude_restart_continuations: true,
                    ..Default::default()
                },
                &send.effect_id(),
                send.command_id(),
                send.thread_id(),
                send.target().run,
            )
            .await
            .map_err(|_| PreviewError::State)
    }

    /// Prepare the exact admitted, leased run. This records server startup
    /// state, not a provider call or provider observation.
    pub fn prepare_claimed_start(
        &self,
        send: &PreviewSend,
        lease: &EffectRow,
    ) -> Result<(), PreviewError> {
        if self.outcome(send)? != Some(FirstSendOutcome::Pending) {
            return Err(PreviewError::State);
        }
        prepare::prepare_claimed_start(&self.db, send, lease)
    }

    /// Compatibility entry point for the two scripted scenarios. No terminal
    /// frames are emitted at start, even if the caller preselects an outcome.
    pub async fn start_generated_turn(
        &mut self,
        send: &PreviewSend,
        mode: PreviewFinish,
    ) -> Result<ActivePreviewTurn, PreviewError> {
        let mut active = self.start_deferred_turn(send).await?;
        active.default_finish = Some(mode);
        Ok(active)
    }

    /// Start only the exact admitted first Send and observe Running. The
    /// caller can choose its terminal action later on this same fake session.
    pub async fn start_deferred_turn(
        &mut self,
        send: &PreviewSend,
    ) -> Result<ActivePreviewTurn, PreviewError> {
        let lease = self
            .claim_start(send, "generated-project-start")
            .await?
            .ok_or(PreviewError::State)?;
        self.prepare_claimed_start(send, &lease)?;
        tokio::time::timeout(GENERATED_TURN_TIMEOUT, start::deliver(self, send, &lease))
            .await
            .map_err(|_| PreviewError::State)?
    }

    pub async fn finish_generated_turn(
        &mut self,
        send: &PreviewSend,
        active: ActivePreviewTurn,
    ) -> Result<FirstSendOutcome, PreviewError> {
        let mode = active.default_finish.ok_or(PreviewError::State)?;
        self.settle_deferred_turn(send, active, mode).await
    }

    /// Resolve the exact live generated turn with one terminal action. An
    /// acknowledgement alone never produces a durable Interrupted outcome.
    pub async fn settle_deferred_turn(
        &mut self,
        send: &PreviewSend,
        mut active: ActivePreviewTurn,
        mode: PreviewFinish,
    ) -> Result<FirstSendOutcome, PreviewError> {
        if active.ordinal != 1
            || active.owner != self.owner
            || &active.thread != send.thread_id()
            || &active.command != send.command_id()
            || active.default_finish.is_some_and(|preset| preset != mode)
            || self.outcome(send)? != Some(FirstSendOutcome::Pending)
        {
            return Err(PreviewError::State);
        }
        match mode {
            PreviewFinish::Complete => complete::complete(self, send, &mut active)?,
            PreviewFinish::Stop => {
                tokio::time::timeout(GENERATED_TURN_TIMEOUT, stop::stop(self, send, &mut active))
                    .await
                    .map_err(|_| PreviewError::State)??;
            }
        }
        match (mode, self.outcome(send)?) {
            (PreviewFinish::Complete, Some(outcome @ FirstSendOutcome::Completed { .. }))
            | (PreviewFinish::Stop, Some(outcome @ FirstSendOutcome::Interrupted)) => Ok(outcome),
            _ => Err(PreviewError::State),
        }
    }
}

fn provider_turn_id(send: &PreviewSend) -> ProviderTurnId {
    ProviderTurnId::new(format!(
        "fixture-project:provider-turn:{}",
        send.command_id()
    ))
}

fn now() -> Timestamp {
    Timestamp::new(
        jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string(),
    )
}

fn model() -> Map<String, Value> {
    Map::from_iter([
        ("instanceId".to_owned(), json!(PREVIEW_INSTANCE)),
        ("model".to_owned(), json!(PREVIEW_MODEL)),
    ])
}

fn provider_template(send: &PreviewSend, now: &Timestamp) -> Value {
    let native = if send.wire() {
        send.wire_native_session_id()
    } else {
        send.thread_id().as_str().to_owned()
    };
    json!({
        "id":send.target().provider_thread.as_str(),
        "appThreadId":send.thread_id().as_str(),
        "providerSessionId":send.provider_session.as_str(),
        "providerInstanceId":PREVIEW_INSTANCE,
        "driver":"acp",
        "status":"idle",
        "nativeThreadRef":{"driver":"acp","nativeId":native,"strength":"strong"},
        "ownerNodeId":null,
        "forkedFrom":null,
        "nativeConversationHeadRef":null,
        "firstRunOrdinal":null,
        "lastRunOrdinal":null,
        "handoffIds":[],
        "pendingBackgroundTasks":[],
        "createdAt":now.as_str(),
        "updatedAt":now.as_str(),
        "contextUsage":null
    })
}

fn request<'a>(
    send: &'a PreviewSend,
    now: &'a Timestamp,
    template: &'a Value,
    model: &'a Map<String, Value>,
) -> FirstSendRequest<'a> {
    FirstSendRequest {
        thread: send.thread_id(),
        message: &send.message,
        target: send.target(),
        provider_template: template,
        model,
        accepted_at: now,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn generated_database_directory_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let store = PreviewStore::new().unwrap();
        let mode = store
            .directory
            .path()
            .metadata()
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0);
    }

    #[tokio::test]
    async fn prepares_only_the_exact_leased_preview_turn() {
        let mut store = PreviewStore::new().unwrap();
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let command = Uuid::new_v4();
        let send = PreviewSend::new(project, thread, command, "Generated A").unwrap();
        let other = PreviewSend::new(project, Uuid::new_v4(), command, "Generated B").unwrap();
        store.register(&send).unwrap();
        store.register(&other).unwrap();
        assert!(store.admit(&send).unwrap());
        assert!(store.admit(&other).unwrap());
        let lease = store
            .claim_start(&send, "preview-worker")
            .await
            .unwrap()
            .unwrap();
        let mut stale = lease.clone();
        stale.attempt_count += 1;
        assert!(store.prepare_claimed_start(&send, &stale).is_err());
        assert!(store.prepare_claimed_start(&other, &lease).is_err());
        let wanted = send.target();
        let run_shape = || {
            store
                .db
                .connection()
                .query_row(
                    "SELECT status, (SELECT count(*) FROM orchestration_events
              WHERE aggregate_kind='thread' AND stream_id=?1)
             FROM orchestration_v2_projection_runs WHERE run_id=?2 AND thread_id=?1",
                    [send.thread_id().as_str(), wanted.run.as_str()],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?)),
                )
                .unwrap()
        };
        assert_eq!(run_shape(), ("starting".to_owned(), 7));
        store.prepare_claimed_start(&send, &lease).unwrap();
        assert!(store.prepare_claimed_start(&send, &lease).is_err());
        assert_eq!(run_shape(), ("running".to_owned(), 12));
        store.reopen().unwrap();
        assert_eq!(
            store.recover_first_outcome(project, thread).unwrap(),
            Some((command, FirstSendOutcome::Pending))
        );
        assert!(
            store
                .claim_start(&other, "other-worker")
                .await
                .unwrap()
                .is_some()
        );
    }
}
