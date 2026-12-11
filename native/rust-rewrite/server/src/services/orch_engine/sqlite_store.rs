//! The engine's [`Store`] over the original `statev2.sqlite`.
//!
//! One instance per state directory per process ([`shared`]), so every RPC
//! connection commits through the same writer and every subscription hears
//! the same committed-event broadcast, as the original's single
//! `OrchestratorV2` layer does.
//!
//! SQLite calls are short and run under one mutex on the caller's task. The
//! original serializes commits per process too (`EventSink` applies batches
//! serially), so holding the lock across a commit is the intended ordering.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::{Connection, OptionalExtension as _, Transaction, TransactionBehavior};
use serde_json::Value;
use tokio::sync::broadcast;

use super::super::orchestration::db::{self, StoreError, Stored as DbStored};
use super::super::orchestration::events::{EventStore, ReadQuery};
use super::super::orchestration::receipts::{Aggregate, Receipt, ReceiptStore};
use super::command::ServerCommand;
use super::effect::PendingEffect;
use super::event::{DomainEvent, EventQuery, StoredEvent};
use super::ids::{CommandId, RunAttemptId, RunId, ThreadId, Timestamp};
use super::outbox_sqlite::SqliteOutbox;
use super::run_fence_sqlite::{require_current_running_attempt, require_current_starting_attempt};
use super::state::{StateFilter, ThreadState};
use super::store::{BoxFut, CommandReceipt, CommitInput, Committed, ReceiptStatus, Store, Stored};

/// How many committed events a slow subscriber may fall behind before it has
/// to resynchronize from the log.
const BROADCAST_CAPACITY: usize = 4096;

pub struct SqliteEngineStore {
    db: Mutex<db::Store>,
    committed: broadcast::Sender<Arc<StoredEvent>>,
}

/// The process-wide store for `state_dir`, opened (and created with the
/// original schema) on first use.
pub fn shared(state_dir: &Path) -> Result<Arc<SqliteEngineStore>, StoreError> {
    static STORES: OnceLock<Mutex<HashMap<PathBuf, Arc<SqliteEngineStore>>>> = OnceLock::new();
    let mut stores = STORES
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| StoreError("engine store registry poisoned".into()))?;
    if let Some(store) = stores.get(state_dir) {
        return Ok(store.clone());
    }
    let store = Arc::new(SqliteEngineStore::open(state_dir)?);
    stores.insert(state_dir.to_owned(), store.clone());
    Ok(store)
}

impl SqliteEngineStore {
    pub fn open(state_dir: &Path) -> Result<Self, StoreError> {
        Ok(Self::from_store(db::Store::open(state_dir)?))
    }

    pub fn from_store(store: db::Store) -> Self {
        let (committed, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            db: Mutex::new(store),
            committed,
        }
    }

    fn with<T>(&self, read: impl FnOnce(&db::Store) -> DbStored<T>) -> Stored<T> {
        let store = self
            .db
            .lock()
            .map_err(|_| StoreError("engine store poisoned".into()))?;
        Ok(read(&store)?)
    }

    /// Runs `write` on the engine's connection, serialized with its commits. The caller owns
    /// the transaction.
    pub fn write<T>(&self, write: impl FnOnce(&Connection) -> DbStored<T>) -> Stored<T> {
        self.with(|store| write(store.connection()))
    }

    /// Runs `read` against the same connection the engine writes through.
    pub fn read<T>(&self, read: impl FnOnce(&Connection) -> DbStored<T>) -> Stored<T> {
        self.with(|store| read(store.connection()))
    }

    /// `EventSink.writeIfRunCurrent` and `writeWithEffects`: events a provider
    /// run raised, with no command behind them. They are fenced on the run's
    /// current attempt, positioned, appended, projected and queued with their
    /// effects in one transaction, then heard by every subscription.
    pub fn write_provider_events(
        &self,
        thread: &ThreadId,
        fence: Option<&RunFence<'_>>,
        mut events: Vec<DomainEvent>,
        effects: &[PendingEffect],
    ) -> Stored<Vec<StoredEvent>> {
        if events.iter().any(|event| event.thread_id() != thread)
            || effects.iter().any(|effect| &effect.thread_id != thread)
        {
            return Err(super::errors::StoreError(
                "provider events are outside their thread".into(),
            ));
        }
        let now = jiff::Timestamp::now();
        let stored = self.with(|store| {
            let tx =
                Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
            match fence {
                Some(RunFence {
                    run,
                    attempt,
                    phase: RunPhase::Starting,
                }) => require_current_starting_attempt(&tx, thread, run, attempt)?,
                Some(RunFence {
                    run,
                    attempt,
                    phase: RunPhase::Running,
                }) => require_current_running_attempt(&tx, thread, run, attempt)?,
                None => {}
            }
            super::projection_sqlite::normalize_turn_items(&tx, &mut events)?;
            let rows: Vec<_> = events
                .iter()
                .map(super::store_sqlite::agent_event)
                .collect();
            let appended = EventStore::append_in_transaction(&tx, None, &rows)?;
            let stored = appended
                .iter()
                .zip(&events)
                .map(|(row, event)| {
                    Ok(StoredEvent {
                        sequence: u64::try_from(row.sequence)
                            .map_err(|_| StoreError("negative event sequence".into()))?,
                        command_id: None,
                        event: event.clone(),
                    })
                })
                .collect::<DbStored<Vec<_>>>()?;
            super::projection_sqlite::apply_stored(&tx, &stored)?;
            SqliteOutbox::enqueue_in(&tx, effects, now)?;
            tx.commit()?;
            Ok(stored)
        })?;
        for event in &stored {
            let _ = self.committed.send(Arc::new(event.clone()));
        }
        Ok(stored)
    }
}

/// The run status a provider write expects to find.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RunPhase {
    Starting,
    Running,
}

/// `writeIfRunCurrent`'s `activeAttemptId` and `expectedStatus`.
#[derive(Clone, Copy, Debug)]
pub struct RunFence<'a> {
    pub run: &'a RunId,
    pub attempt: &'a RunAttemptId,
    pub phase: RunPhase,
}

impl Store for SqliteEngineStore {
    fn load_state<'a>(
        &'a self,
        thread: &'a ThreadId,
        filter: &'a StateFilter,
    ) -> BoxFut<'a, Stored<ThreadState>> {
        Box::pin(async move { self.with(|store| load_state(store.connection(), thread, filter)) })
    }

    fn latest_sequence<'a>(&'a self, thread: Option<&'a ThreadId>) -> BoxFut<'a, Stored<u64>> {
        Box::pin(async move {
            self.with(|store| {
                let sequence =
                    EventStore::new(store).latest_agent_sequence(thread.map(ThreadId::as_str))?;
                Ok(u64::try_from(sequence).unwrap_or(0))
            })
        })
    }

    fn read_events<'a>(&'a self, query: &'a EventQuery) -> BoxFut<'a, Stored<Vec<StoredEvent>>> {
        Box::pin(async move {
            self.with(|store| {
                let rows = EventStore::new(store).read_agent_events(&ReadQuery {
                    after_sequence: i64::try_from(query.after_sequence).unwrap_or(i64::MAX),
                    through_sequence: query
                        .through_sequence
                        .map(|through| i64::try_from(through).unwrap_or(i64::MAX)),
                    thread_id: query.thread_id.as_ref().map(|id| id.as_str().to_owned()),
                    command_id: query.command_id.as_ref().map(|id| id.as_str().to_owned()),
                    event_type: query.event_type.clone(),
                    limit: query
                        .limit
                        .map(|limit| i64::try_from(limit).unwrap_or(i64::MAX)),
                })?;
                rows.into_iter()
                    .map(|row| {
                        Ok(StoredEvent {
                            sequence: u64::try_from(row.sequence).unwrap_or(0),
                            command_id: row.command_id.map(CommandId::new),
                            event: DomainEvent::decode(&row.event)
                                .map_err(|invalid| StoreError(invalid.0))?,
                        })
                    })
                    .collect()
            })
        })
    }

    fn receipt<'a>(&'a self, id: &'a CommandId) -> BoxFut<'a, Stored<Option<CommandReceipt>>> {
        Box::pin(async move {
            self.with(|store| {
                Ok(ReceiptStore::new(store)
                    .get_thread(id.as_str())?
                    .map(|receipt| CommandReceipt {
                        command_id: CommandId::new(receipt.command_id),
                        thread_id: ThreadId::new(receipt.aggregate_id),
                        command_type: receipt.command_type,
                        accepted_at: Timestamp::new(receipt.accepted_at),
                        result_sequence: u64::try_from(receipt.result_sequence).unwrap_or(0),
                        status: ReceiptStatus::parse(&receipt.status),
                        error: receipt.error,
                    }))
            })
        })
    }

    fn reject<'a>(
        &'a self,
        command: &'a ServerCommand,
        accepted_at: Timestamp,
        detail: &'a str,
    ) -> BoxFut<'a, Stored<()>> {
        Box::pin(async move {
            self.with(|store| {
                let sequence = EventStore::new(store)
                    .latest_agent_sequence(Some(command.thread_id().as_str()))?;
                ReceiptStore::new(store).insert_if_absent(&Receipt {
                    command_id: command.command_id().as_str().to_owned(),
                    aggregate_kind: Aggregate::Thread,
                    aggregate_id: command.thread_id().as_str().to_owned(),
                    command_type: command.type_tag().to_owned(),
                    accepted_at: accepted_at.as_str().to_owned(),
                    result_sequence: sequence,
                    status: ReceiptStatus::Rejected.as_str().to_owned(),
                    error: Some(detail.to_owned()),
                })?;
                Ok(())
            })
        })
    }

    fn commit<'a>(&'a self, input: CommitInput<'a>) -> BoxFut<'a, Stored<Committed>> {
        Box::pin(async move {
            let committed =
                self.with(|store| super::store_sqlite::commit_projected(store, input))?;
            for event in &committed.result.stored_events {
                let _ = self.committed.send(Arc::new(event.clone()));
            }
            Ok(committed.result)
        })
    }

    fn subscribe_committed(&self) -> broadcast::Receiver<Arc<StoredEvent>> {
        self.committed.subscribe()
    }

    fn write_system<'a>(
        &'a self,
        thread: &'a ThreadId,
        events: Vec<DomainEvent>,
        effects: &'a [PendingEffect],
    ) -> BoxFut<'a, Stored<Vec<StoredEvent>>> {
        Box::pin(async move { self.write_provider_events(thread, None, events, effects) })
    }

    fn effect_unsettled<'a>(&'a self, effect: &'a str) -> BoxFut<'a, Stored<bool>> {
        Box::pin(async move {
            self.read(|sql| {
                Ok(sql
                    .query_row(
                        "SELECT 1 FROM orchestration_v2_effect_outbox
                         WHERE effect_id = ?1 AND status IN ('pending', 'running')",
                        [effect],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some())
            })
        })
    }
}

/// The whole aggregate the deciders read, deleted threads included (the read
/// side hides those; a decider has to see them to refuse). The filter only
/// narrows the turn items, the one collection that grows without bound.
pub fn load_state(
    sql: &Connection,
    thread: &ThreadId,
    filter: &StateFilter,
) -> DbStored<ThreadState> {
    let id = thread.as_str();
    let all = |table: &str, order: &str| payloads(sql, table, "thread_id = ?1", order, id);
    let turn_items = match &filter.turn_item_run_ids {
        Some(runs) => {
            let mut items = Vec::new();
            for run in runs {
                let mut rows = match run {
                    Some(run) => payloads_two(
                        sql,
                        "turn_items",
                        "thread_id = ?1 AND run_id = ?2",
                        "ordinal ASC, turn_item_id ASC",
                        id,
                        run.as_str(),
                    )?,
                    None => payloads(
                        sql,
                        "turn_items",
                        "thread_id = ?1 AND run_id IS NULL",
                        "ordinal ASC, turn_item_id ASC",
                        id,
                    )?,
                };
                items.append(&mut rows);
            }
            items
        }
        None => all("turn_items", "ordinal ASC, turn_item_id ASC")?,
    };
    let thread_row = payloads(sql, "threads", "thread_id = ?1", "thread_id", id)?
        .into_iter()
        .next();
    let updated_at = thread_row
        .as_ref()
        .and_then(|thread| thread.get("updatedAt"))
        .and_then(Value::as_str)
        .map(Timestamp::new)
        .unwrap_or_else(|| Timestamp::new(""));
    Ok(ThreadState {
        thread: thread_row,
        runs: all("runs", "ordinal ASC")?,
        attempts: all("run_attempts", "run_id ASC, attempt_ordinal ASC")?,
        nodes: all("nodes", "COALESCE(started_at, ''), node_id ASC")?,
        subagents: all("subagents", "COALESCE(started_at, ''), subagent_id ASC")?,
        provider_sessions: payloads(
            sql,
            "provider_sessions",
            "provider_session_id IN (
               SELECT provider_session_id
               FROM orchestration_v2_projection_provider_session_bindings WHERE thread_id = ?1)",
            "updated_at ASC, provider_session_id ASC",
            id,
        )?,
        provider_threads: all(
            "provider_threads",
            "COALESCE(first_run_ordinal, 0), provider_thread_id ASC",
        )?,
        provider_turns: all("provider_turns", "provider_thread_id ASC, ordinal ASC")?,
        runtime_requests: all("runtime_requests", "created_at ASC, runtime_request_id ASC")?,
        messages: all("messages", "created_at ASC, message_id ASC")?,
        plans: all("plans", "plan_id ASC")?,
        turn_items,
        checkpoint_scopes: all(
            "checkpoint_scopes",
            "ordinal_within_parent ASC, scope_id ASC",
        )?,
        checkpoints: all("checkpoints", "scope_id ASC, ordinal_within_scope ASC")?,
        context_handoffs: all("context_handoffs", "rowid ASC")?,
        context_transfers: payloads(
            sql,
            "context_transfers",
            "source_thread_id = ?1 OR target_thread_id = ?1",
            "rowid ASC",
            id,
        )?,
        updated_at,
        cascade: cascade(sql, id)?,
        latest_run_completed_at: crate::services::orchestration::shell::latest_run_completed_at(
            sql, id,
        )?,
        pending_restart_continuations: pending_restart_continuations(sql, id)?,
    })
}

/// The runs `awaitsRestartContinuation` holds Stop for: the original reads
/// `effectOutbox.get("effect:restart-continuation:<run>")` per run.
fn pending_restart_continuations(sql: &Connection, id: &str) -> DbStored<Vec<String>> {
    let mut statement = sql.prepare(
        "SELECT run.run_id FROM orchestration_v2_projection_runs AS run
         JOIN orchestration_v2_effect_outbox AS effect
           ON effect.effect_id = 'effect:restart-continuation:' || run.run_id
         WHERE run.thread_id = ?1 AND effect.status IN ('pending', 'running')
         ORDER BY run.ordinal",
    )?;
    let rows = statement.query_map([id], |row| row.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn cascade(sql: &Connection, id: &str) -> DbStored<super::state::Cascade> {
    let ids = |condition: &str| -> DbStored<Vec<String>> {
        let mut statement = sql.prepare(&format!(
            "SELECT thread_id FROM orchestration_v2_projection_threads
             WHERE deleted_at IS NULL AND thread_id <> ?1 AND {condition}
             ORDER BY thread_id"
        ))?;
        let rows = statement.query_map([id], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    };
    Ok(super::state::Cascade {
        side_chat_ids: ids(
            "json_extract(payload_json, '$.lineage.sideChat') = 1
             AND thread_id IN (SELECT target_thread_id FROM orchestration_v2_projection_context_transfers
                               WHERE source_thread_id = ?1
                                 AND type = 'fork')",
        )?,
        nested_thread_ids: ids("json_extract(payload_json, '$.lineage.parentThreadId') = ?1")?,
    })
}

fn payloads(
    sql: &Connection,
    table: &str,
    filter: &str,
    order: &str,
    id: &str,
) -> DbStored<Vec<Value>> {
    collect(
        sql,
        &format!(
            "SELECT payload_json FROM orchestration_v2_projection_{table}
             WHERE {filter} ORDER BY {order}"
        ),
        &[&id],
    )
}

fn payloads_two(
    sql: &Connection,
    table: &str,
    filter: &str,
    order: &str,
    first: &str,
    second: &str,
) -> DbStored<Vec<Value>> {
    collect(
        sql,
        &format!(
            "SELECT payload_json FROM orchestration_v2_projection_{table}
             WHERE {filter} ORDER BY {order}"
        ),
        &[&first, &second],
    )
}

fn collect(
    sql: &Connection,
    statement: &str,
    params: &[&dyn rusqlite::ToSql],
) -> DbStored<Vec<Value>> {
    let mut prepared = sql.prepare(statement)?;
    let rows = prepared
        .query_map(params, |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows
        .iter()
        .filter_map(|text| serde_json::from_str(text).ok())
        .collect())
}
