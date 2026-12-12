//! `provider-turn.start` for provider instances that have an ACP adapter
//! registered here.
//!
//! No production code registers one: this tree has no launcher that passes the
//! sealed-artifact and host preflight gates, so on a real server the registry
//! stays empty and the effect stays pending exactly as before. A test, or a
//! future gated supervisor, calls [`register_adapter`] with an adapter over an
//! injected stream.
//!
//! The start mirrors `ProviderTurnStartService.start` and the settlement
//! mirrors `RunExecutionService.writeFinalRunEvents` and the
//! `ProviderEventIngestor` mappings, for the text-only turn the Rust ACP
//! adapter supports. The adapter speaks its own ids (`wire-acp:<session>`) and
//! driver (`acp`); every record is translated to the instance's driver and the
//! placeholder provider thread the dispatch reserved before it is stored.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use rusqlite::Connection;
use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, watch};

use super::{
    decide_run::stop::encode_id_component,
    effect::{EffectRequest, PendingEffect},
    event::{DomainEvent, EventBase, EventKind},
    ids::{
        CommandId, EffectId, IdAllocator, NodeId, ProviderInstanceId, ProviderSessionId,
        RunAttemptId, RunId, ThreadId, Timestamp,
    },
    outbox::{ClaimRequest, Outbox},
    outbox_sqlite::SqliteOutbox,
    provider::{
        AdapterEvent, EnsureThreadInput, OpenSessionInput, ProviderAdapter, ProviderSession,
        TurnInput,
    },
    provider_registry::ProviderRegistry,
    sqlite_store::{self, RunFence, RunPhase, SqliteEngineStore},
    state::{StateFilter, ThreadState, field, record_id},
    store::Stored,
    worker::retry_delay_ms,
};

/// `EffectWorker`'s default retry budget.
const MAX_ATTEMPTS: u32 = 5;

/// `START_GAVE_UP_MESSAGE` in `ProviderTurnStartService.ts`.
const START_GAVE_UP_MESSAGE: &str = "T3 Code could not start this turn. Send the message again; if it keeps failing, check the server logs.";

#[path = "steer_recovery.rs"]
mod steer_recovery;

const ADAPTER_DRIVER: &str = "acp";

struct Live {
    owner: ThreadId,
    app_thread: String,
    instance: ProviderInstanceId,
    session: Arc<dyn ProviderSession>,
    /// The thread record in the adapter's own id space.
    thread: Value,
}

pub(super) async fn sessions_for(state_dir: &Path, owner: &ThreadId) -> Vec<(String, String)> {
    let Some(runtime) = existing(state_dir) else {
        return Vec::new();
    };
    runtime
        .sessions
        .lock()
        .await
        .iter()
        .filter(|(_, live)| &live.owner == owner)
        .map(|(id, live)| (id.clone(), live.app_thread.clone()))
        .collect()
}

/// Snapshot live bindings before asking adapters about capabilities. Never
/// hold the session map lock across an adapter call.
pub(super) async fn steering_sessions_for(
    state_dir: &Path,
    owner: &ThreadId,
) -> Vec<(String, String)> {
    let Some(runtime) = existing(state_dir) else {
        return Vec::new();
    };
    let bindings: Vec<_> = runtime
        .sessions
        .lock()
        .await
        .iter()
        .filter(|(_, live)| &live.owner == owner)
        .map(|(id, live)| (id.clone(), live.app_thread.clone(), live.instance.clone()))
        .collect();
    let mut eligible = Vec::new();
    for (session, thread, instance) in bindings {
        if let Ok(adapter) = runtime.registry.get(&instance)
            && let Ok(caps) = adapter.capabilities().await
            && caps
                .get("turns")
                .and_then(|v| v.get("supportsActiveSteering"))
                == Some(&Value::Bool(true))
        {
            eligible.push((session, thread));
        }
    }
    eligible
}

struct AcpRuntime {
    registry: ProviderRegistry,
    sessions: tokio::sync::Mutex<HashMap<String, Live>>,
    ingesting: watch::Sender<usize>,
}

fn runtimes() -> &'static Mutex<HashMap<PathBuf, Arc<AcpRuntime>>> {
    static RUNTIMES: OnceLock<Mutex<HashMap<PathBuf, Arc<AcpRuntime>>>> = OnceLock::new();
    RUNTIMES.get_or_init(Mutex::default)
}

fn existing(state_dir: &Path) -> Option<Arc<AcpRuntime>> {
    runtimes()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(state_dir)
        .cloned()
}

fn runtime(state_dir: &Path) -> Arc<AcpRuntime> {
    Arc::clone(
        runtimes()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(state_dir.to_path_buf())
            .or_insert_with(|| {
                Arc::new(AcpRuntime {
                    registry: ProviderRegistry::new(),
                    sessions: tokio::sync::Mutex::new(HashMap::new()),
                    ingesting: watch::channel(0).0,
                })
            }),
    )
}

/// Serves `provider-turn.start` for the adapter's instance in `state_dir`,
/// replacing any adapter it had, and wakes the worker for rows already queued.
pub fn register_adapter(state_dir: &Path, adapter: Arc<dyn ProviderAdapter>) {
    runtime(state_dir).registry.register(adapter);
    if tokio::runtime::Handle::try_current().is_ok() {
        super::effect_worker::wake(state_dir);
    }
}

/// An instance that was disabled or removed: its adapter and the sessions it
/// opened are dropped, and its queued starts stay pending.
pub async fn retire_adapter(state_dir: &Path, instance: &ProviderInstanceId) {
    let Some(runtime) = existing(state_dir) else {
        return;
    };
    runtime.registry.retire(instance);
    runtime
        .sessions
        .lock()
        .await
        .retain(|_, live| &live.instance != instance);
}

/// Resolves once every started turn has settled its run, for a caller that
/// needs the log quiet.
pub async fn wait_idle(state_dir: &Path) {
    let Some(runtime) = existing(state_dir) else {
        return;
    };
    let mut idle = runtime.ingesting.subscribe();
    let _ = idle.wait_for(|active| *active == 0).await;
}

struct Active(Arc<AcpRuntime>);

impl Active {
    fn begin(runtime: &Arc<AcpRuntime>) -> Self {
        runtime.ingesting.send_modify(|active| *active += 1);
        Self(Arc::clone(runtime))
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.ingesting.send_modify(|active| *active -= 1);
    }
}

struct Candidate {
    effect: EffectId,
    command: CommandId,
    thread: ThreadId,
    run: RunId,
}

/// Pending effects of `effect_type` whose run belongs to one of `instances`.
fn pending_effects(
    sql: &Connection,
    effect_type: &str,
    instances: &[String],
) -> rusqlite::Result<Vec<Candidate>> {
    let marks = vec!["?"; instances.len()].join(",");
    let mut statement = sql.prepare(&format!(
        "SELECT effect.effect_id, effect.command_id, effect.thread_id, run.run_id
         FROM orchestration_v2_effect_outbox AS effect
         JOIN orchestration_v2_projection_runs AS run
           ON run.run_id = json_extract(effect.payload_json, '$.runId')
          AND run.thread_id = effect.thread_id
         WHERE effect.status = 'pending' AND effect.effect_type = '{effect_type}'
           AND run.provider_instance_id IN ({marks})
         ORDER BY effect.rowid"
    ))?;
    let rows = statement.query_map(rusqlite::params_from_iter(instances), |row| {
        Ok(Candidate {
            effect: EffectId::new(row.get::<_, String>(0)?),
            command: CommandId::new(row.get::<_, String>(1)?),
            thread: ThreadId::new(row.get::<_, String>(2)?),
            run: RunId::new(row.get::<_, String>(3)?),
        })
    })?;
    rows.collect()
}

/// Claims and runs one pending `provider-turn.start` whose instance has a
/// registered adapter; false when there is none. `EffectWorker.runOnce`
/// settles it: a failure is retried with the original's backoff, and the last
/// attempt fails the starting run (`failStartingRun`).
pub(super) async fn run_next(outbox: &SqliteOutbox, state_dir: &Path) -> Stored<bool> {
    let Some(runtime) = existing(state_dir) else {
        return Ok(false);
    };
    let instances: Vec<String> = runtime
        .registry
        .list()
        .iter()
        .map(|instance| instance.as_str().to_owned())
        .collect();
    if instances.is_empty() {
        return Ok(false);
    }
    let store = sqlite_store::shared(state_dir)?;
    if deliver_control(&runtime, &store, outbox, state_dir).await? {
        return Ok(true);
    }
    let candidates =
        store.read(|sql| Ok(pending_effects(sql, "provider-turn.start", &instances)?))?;
    for candidate in candidates {
        let worker_id = uuid::Uuid::new_v4().to_string();
        let claimed = outbox
            .claim_scoped_start(
                &ClaimRequest {
                    worker_id: worker_id.clone(),
                    exclude_restart_continuations: true,
                    ..ClaimRequest::default()
                },
                &candidate.effect,
                &candidate.command,
                &candidate.thread,
            )
            .await;
        let Ok(Some(row)) = claimed else { continue };
        let started = start(
            &runtime,
            &store,
            state_dir,
            &candidate.thread,
            &candidate.run,
        )
        .await;
        match started {
            Ok(()) => {
                outbox.succeed(&row.id, &worker_id).await?;
            }
            Err(error) if row.attempt_count < MAX_ATTEMPTS => {
                outbox
                    .retry(
                        &row.id,
                        &worker_id,
                        &error,
                        retry_delay_ms(row.attempt_count),
                    )
                    .await?;
            }
            Err(error) => match fail_starting_run(&store, &candidate.thread, &candidate.run) {
                Ok(()) => {
                    outbox.succeed(&row.id, &worker_id).await?;
                    run_ended(state_dir, &candidate.thread, &candidate.run, false).await;
                }
                Err(_) => {
                    outbox.fail(&row.id, &worker_id, &error).await?;
                }
            },
        };
        return Ok(true);
    }
    // No checkpoint workspace exists here, so a capture can never run. Left
    // pending it would hold back every later effect of its thread, the next
    // message's start included. The run's checkpoint stays unavailable, and
    // the queue the capture held back starts now, as the reaction to a failed
    // capture does in the original.
    let captures = store.read(|sql| Ok(pending_effects(sql, "checkpoint.capture", &instances)?))?;
    for capture in captures {
        if outbox
            .fail_pending(
                &capture.effect,
                "Checkpoint capture needs a workspace runtime this server does not host yet.",
            )
            .await?
        {
            run_ended(state_dir, &capture.thread, &capture.run, true).await;
            return Ok(true);
        }
    }
    Ok(false)
}

/// A run ended or its capture gave up: the next queued message starts.
async fn run_ended(state_dir: &Path, thread: &ThreadId, run: &RunId, after_capture_failure: bool) {
    super::decide_message::queue_drain::after_run_ended_in(
        state_dir,
        thread,
        run.as_str(),
        after_capture_failure,
    )
    .await;
}

fn by_id<'a>(rows: &'a [Value], id: &str) -> Option<&'a Value> {
    rows.iter().find(|row| record_id(row) == Some(id))
}

fn load(
    store: &SqliteEngineStore,
    thread: &ThreadId,
    runs: Vec<Option<RunId>>,
) -> Result<ThreadState, String> {
    store
        .read(|sql| {
            sqlite_store::load_state(
                sql,
                thread,
                &StateFilter {
                    turn_item_run_ids: Some(runs),
                    ..StateFilter::default()
                },
            )
        })
        .map_err(|error| error.0)
}

fn kind(tag: &str) -> Result<EventKind, String> {
    EventKind::parse(tag).ok_or_else(|| format!("unknown event kind {tag}"))
}

/// The bases the original stamps: run-level events carry the run, root node
/// and instance; provider-raised ones also the driver; the provider thread
/// and session records carry no run.
struct Stamp<'a> {
    thread: &'a ThreadId,
    run: &'a RunId,
    node: &'a NodeId,
    instance: &'a ProviderInstanceId,
    driver: &'a str,
    at: &'a Timestamp,
    ids: IdAllocator,
}

impl Stamp<'_> {
    fn base(&mut self) -> EventBase {
        EventBase::server(
            self.ids.next_event_id(),
            self.thread.clone(),
            self.at.clone(),
        )
        .with_provider_instance(self.instance.clone())
    }

    fn of_run(&mut self, tag: &str, payload: Value) -> Result<DomainEvent, String> {
        let base = self
            .base()
            .with_run(self.run.clone())
            .with_node(self.node.clone());
        Ok(DomainEvent::new(base, kind(tag)?, payload))
    }

    fn of_provider(&mut self, tag: &str, payload: Value) -> Result<DomainEvent, String> {
        let mut base = self.base();
        base.driver = Some(self.driver.to_owned());
        Ok(DomainEvent::new(base, kind(tag)?, payload))
    }

    fn of_provider_run(&mut self, tag: &str, payload: Value) -> Result<DomainEvent, String> {
        let mut base = self
            .base()
            .with_run(self.run.clone())
            .with_node(self.node.clone());
        base.driver = Some(self.driver.to_owned());
        Ok(DomainEvent::new(base, kind(tag)?, payload))
    }

    fn of_thread(&mut self, tag: &str, payload: Value) -> Result<DomainEvent, String> {
        Ok(DomainEvent::new(self.base(), kind(tag)?, payload))
    }
}

fn text<'a>(record: &'a Value, key: &str) -> Result<&'a str, String> {
    field(record, key).ok_or_else(|| format!("record has no {key}"))
}

fn selection(run: &Value) -> Result<Map<String, Value>, String> {
    run.get("modelSelection")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| "run has no model selection".to_owned())
}

/// `ProviderTurnStartService.start` through the first `writeIfRunCurrent`,
/// then the turn start of `RunExecutionService.startRootRun`.
async fn start(
    runtime: &Arc<AcpRuntime>,
    store: &Arc<SqliteEngineStore>,
    state_dir: &Path,
    thread_id: &ThreadId,
    run_id: &RunId,
) -> Result<(), String> {
    let state = load(store, thread_id, vec![])?;
    let run = by_id(&state.runs, run_id.as_str())
        .ok_or_else(|| format!("Run {run_id} was not found."))?;
    if field(run, "status") != Some("starting") {
        return Ok(());
    }
    let attempt =
        by_id(&state.attempts, text(run, "activeAttemptId")?).ok_or("run has no active attempt")?;
    let node = by_id(&state.nodes, text(run, "rootNodeId")?).ok_or("run has no root node")?;
    let placeholder = by_id(&state.provider_threads, text(run, "providerThreadId")?)
        .ok_or("run has no provider thread")?;
    let message =
        by_id(&state.messages, text(run, "userMessageId")?).ok_or("run has no user message")?;
    let app_thread = state.thread.as_ref().ok_or("thread is missing")?;
    let instance = ProviderInstanceId::new(text(run, "providerInstanceId")?);
    let adapter = runtime
        .registry
        .get(&instance)
        .map_err(|error| error.message())?;
    let driver = text(placeholder, "driver")?.to_owned();
    let session_id = text(placeholder, "providerSessionId")?.to_owned();
    let model = selection(run)?;
    let app_thread_id = text(placeholder, "id")?.to_owned();

    let (live_session, adapter_thread, fresh) = {
        let mut sessions = runtime.sessions.lock().await;
        match sessions.get(&session_id) {
            Some(live) => (Arc::clone(&live.session), live.thread.clone(), false),
            None => {
                if !placeholder["nativeThreadRef"].is_null() {
                    return Err(
                        "The provider session of this thread is gone and its history cannot be \
                         restored here."
                            .to_owned(),
                    );
                }
                let session = adapter
                    .open_session(OpenSessionInput {
                        thread_id: thread_id.clone(),
                        provider_session_id: ProviderSessionId::new(session_id.clone()),
                        model_selection: model.clone(),
                        runtime_policy: Map::new(),
                        rest: Map::new(),
                    })
                    .await
                    .map_err(|error| error.to_string())?;
                let loaded = session
                    .ensure_thread(EnsureThreadInput {
                        thread_id: thread_id.clone(),
                        model_selection: model.clone(),
                        runtime_policy: Map::new(),
                        rest: Map::new(),
                    })
                    .await
                    .map_err(|error| error.to_string())?;
                sessions.insert(
                    session_id.clone(),
                    Live {
                        owner: thread_id.clone(),
                        app_thread: app_thread_id.clone(),
                        instance: instance.clone(),
                        session: Arc::clone(&session),
                        thread: loaded.clone(),
                    },
                );
                (session, loaded, true)
            }
        }
    };

    let ordinal = run
        .get("ordinal")
        .and_then(Value::as_i64)
        .ok_or("run has no ordinal")?;
    let prior_turns: Vec<i64> = state
        .provider_turns
        .iter()
        .filter(|turn| field(turn, "providerThreadId") == Some(app_thread_id.as_str()))
        .filter_map(|turn| turn.get("ordinal").and_then(Value::as_i64))
        .collect();
    let turn_ordinal = prior_turns.iter().max().map_or(1, |max| max + 1);
    let now = Timestamp::now();
    let native = adapter_thread["nativeThreadRef"]["nativeId"]
        .as_str()
        .ok_or("adapter thread has no native session")?
        .to_owned();

    let mut session_record = live_session.provider_session().clone();
    session_record["driver"] = json!(driver);
    let mut running_thread = adapter_thread.clone();
    running_thread["id"] = json!(app_thread_id);
    running_thread["driver"] = json!(driver);
    running_thread["nativeThreadRef"]["driver"] = json!(driver);
    running_thread["ownerNodeId"] = placeholder["ownerNodeId"].clone();
    running_thread["createdAt"] = placeholder["createdAt"].clone();
    running_thread["contextUsage"] = Value::Null;
    running_thread["firstRunOrdinal"] = placeholder
        .get("firstRunOrdinal")
        .filter(|first| !first.is_null())
        .cloned()
        .unwrap_or(json!(ordinal));
    running_thread["lastRunOrdinal"] = json!(ordinal);
    running_thread["status"] = json!("active");
    running_thread["updatedAt"] = json!(now);

    let mut running_run = run.clone();
    running_run["status"] = json!("running");
    if running_run["startedAt"].is_null() {
        running_run["startedAt"] = json!(now);
    }
    let mut running_attempt = attempt.clone();
    running_attempt["nativeThreadId"] = json!(native);
    running_attempt["status"] = json!("running");
    running_attempt["startedAt"] = json!(now);
    running_attempt["startedModes"] = json!({
        "runtimeMode": app_thread["runtimeMode"],
        "interactionMode": app_thread["interactionMode"],
    });
    let mut running_node = node.clone();
    running_node["status"] = json!("running");
    running_node["startedAt"] = json!(now);

    let attempt_id = RunAttemptId::new(text(attempt, "id")?);
    let root = NodeId::new(text(node, "id")?);
    let mut stamp = Stamp {
        thread: thread_id,
        run: run_id,
        node: &root,
        instance: &instance,
        driver: &driver,
        at: &now,
        ids: IdAllocator::random(),
    };
    let mut events = Vec::new();
    if fresh {
        events.push(stamp.of_provider("provider-session.attached", session_record.clone())?);
    }
    events.push(stamp.of_provider("provider-session.updated", session_record)?);
    events.push(stamp.of_provider("provider-thread.updated", running_thread.clone())?);
    events.push(stamp.of_run("run.updated", running_run)?);
    events.push(stamp.of_run("run-attempt.updated", running_attempt)?);
    events.push(stamp.of_run("node.updated", running_node)?);
    let fence = RunFence {
        run: run_id,
        attempt: &attempt_id,
        phase: RunPhase::Starting,
    };
    if let Err(error) = store.write_provider_events(thread_id, Some(&fence), events, &[]) {
        let current = load(store, thread_id, vec![])?;
        let still_ours = by_id(&current.runs, run_id.as_str()).is_some_and(|run| {
            field(run, "status") == Some("starting")
                && field(run, "activeAttemptId") == Some(attempt_id.as_str())
        });
        return if still_ours { Err(error.0) } else { Ok(()) };
    }

    let turn = Turn {
        thread: thread_id.clone(),
        run: run_id.clone(),
        root,
        instance,
        driver,
        app_provider_thread: app_thread_id,
        adapter_provider_thread: text(&adapter_thread, "id")?.to_owned(),
        session: session_id,
        turn_ordinal,
        running_thread,
    };
    let mut adapter_running = adapter_thread.clone();
    adapter_running["status"] = json!("active");
    adapter_running["firstRunOrdinal"] = turn.running_thread["firstRunOrdinal"].clone();
    adapter_running["lastRunOrdinal"] = json!(ordinal);
    let mut adapter_app_thread = app_thread.clone();
    adapter_app_thread["activeProviderThreadId"] = json!(turn.adapter_provider_thread);
    let mut rest = Map::new();
    if !prior_turns.is_empty() {
        rest.insert("nativeThreadHasTurns".into(), json!(true));
    }
    let input = TurnInput {
        thread_id: thread_id.clone(),
        run_id: run_id.clone(),
        run_ordinal: ordinal,
        provider_turn_ordinal: turn_ordinal,
        attempt_id: attempt_id.clone(),
        root_node_id: turn.root.clone(),
        app_thread: adapter_app_thread,
        provider_thread: adapter_running,
        message: json!({
            "messageId": message["id"],
            "text": message["text"],
            "attachments": [],
            "createdBy": message["createdBy"],
            "creationSource": message["creationSource"],
        }),
        model_selection: model,
        runtime_policy: Map::from_iter([
            ("runtimeMode".to_owned(), app_thread["runtimeMode"].clone()),
            (
                "interactionMode".to_owned(),
                app_thread["interactionMode"].clone(),
            ),
            ("cwd".to_owned(), Value::Null),
        ]),
        rest,
    };
    let frames = live_session.subscribe();
    let guard = Active::begin(runtime);
    match live_session.start_turn(input).await {
        Ok(()) => {
            let runtime = Arc::clone(runtime);
            let store = Arc::clone(store);
            let state_dir = state_dir.to_path_buf();
            tokio::spawn(async move {
                let _guard = guard;
                ingest(&runtime, &store, &state_dir, &turn, frames).await;
            });
        }
        Err(error) => {
            let failed = Settle::failed(
                &turn,
                provider_failure("provider_error", &error.message),
                false,
                format!(
                    "provider-turn:provider:{}:native-turn:{}",
                    encode_id_component(&turn.driver),
                    encode_id_component(&format!("failed:{attempt_id}"))
                ),
                turn.turn_ordinal * 100 + 1,
                None,
            );
            match settle(store, state_dir, &turn, failed) {
                Ok(()) => run_ended(state_dir, thread_id, run_id, false).await,
                Err(error) => eprintln!("ACP run settlement failed for {run_id}: {error}"),
            }
        }
    }
    Ok(())
}

/// `makeProviderFailure`.
fn provider_failure(class: &str, message: &str) -> Value {
    json!({"class": class, "message": message, "code": null, "retryable": null})
}

struct Turn {
    thread: ThreadId,
    run: RunId,
    root: NodeId,
    instance: ProviderInstanceId,
    driver: String,
    app_provider_thread: String,
    adapter_provider_thread: String,
    session: String,
    turn_ordinal: i64,
    running_thread: Value,
}

impl Turn {
    /// The adapter's ids and driver rewritten to what the app stores.
    fn to_app(&self, value: &mut Value) {
        match value {
            Value::String(text) if *text == self.adapter_provider_thread => {
                *text = self.app_provider_thread.clone();
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.to_app(item)),
            Value::Object(fields) => {
                for (key, item) in fields.iter_mut() {
                    if key == "driver" && item == ADAPTER_DRIVER {
                        *item = json!(self.driver);
                    } else {
                        self.to_app(item);
                    }
                }
            }
            _ => {}
        }
    }
}

/// What a root turn ended as, `ProviderTerminalEvent` for the statuses this
/// server settles.
struct Settle {
    status: &'static str,
    failure: Option<Value>,
    broken: bool,
    provider_turn: String,
    failure_ordinal: i64,
    /// The stored root turn when the run ends without the provider closing it.
    abandoned: Option<Value>,
}

impl Settle {
    fn completed() -> Self {
        Self {
            status: "completed",
            failure: None,
            broken: false,
            provider_turn: String::new(),
            failure_ordinal: 0,
            abandoned: None,
        }
    }

    fn failed(
        _turn: &Turn,
        failure: Value,
        broken: bool,
        provider_turn: String,
        failure_ordinal: i64,
        abandoned: Option<Value>,
    ) -> Self {
        Self {
            status: "failed",
            failure: Some(failure),
            broken,
            provider_turn,
            failure_ordinal,
            abandoned,
        }
    }
}

/// `ProviderEventIngestor.normalize` for the event kinds a text-only ACP turn
/// raises, written under the running fence, until the root turn's terminal.
async fn ingest(
    runtime: &Arc<AcpRuntime>,
    store: &Arc<SqliteEngineStore>,
    state_dir: &Path,
    turn: &Turn,
    mut frames: broadcast::Receiver<AdapterEvent>,
) {
    let mut latest_turn: Option<Value> = None;
    let settled = loop {
        let event = match frames.recv().await {
            Ok(event) => event,
            Err(error) => {
                let message = match error {
                    broadcast::error::RecvError::Lagged(_) => {
                        "The provider event stream fell behind."
                    }
                    broadcast::error::RecvError::Closed => {
                        "Provider event stream ended without a root terminal."
                    }
                };
                break Settle::failed(
                    turn,
                    provider_failure("provider_error", message),
                    true,
                    latest_turn
                        .as_ref()
                        .and_then(|latest| field(latest, "id"))
                        .map_or_else(|| format!("failed:{}", turn.run), str::to_owned),
                    turn.turn_ordinal * 100 + 1,
                    abandon(latest_turn.as_ref()),
                );
            }
        };
        match event.kind.as_str() {
            "provider_turn.updated" => {
                let Some(mut provider_turn) = event.field("providerTurn").cloned() else {
                    continue;
                };
                turn.to_app(&mut provider_turn);
                latest_turn = Some(provider_turn.clone());
                if let Err(error) = write(store, turn, |stamp| {
                    Ok(vec![
                        stamp.of_provider_run("provider-turn.updated", provider_turn)?,
                    ])
                }) {
                    eprintln!("ACP provider turn write failed for {}: {error}", turn.run);
                }
            }
            "message.updated" => {
                let Some(mut message) = event.field("message").cloned() else {
                    continue;
                };
                turn.to_app(&mut message);
                message["createdBy"] = json!("agent");
                message["creationSource"] = json!("provider");
                let provider_turn = latest_turn
                    .as_ref()
                    .and_then(|latest| field(latest, "id"))
                    .map(str::to_owned);
                if let Err(error) = write(store, turn, |stamp| {
                    let mut events =
                        vec![stamp.of_provider_run("message.updated", message.clone())?];
                    if message["role"] == "assistant" && message["streaming"] == false {
                        events.push(stamp.of_provider_run(
                            "turn-item.updated",
                            assistant_item(turn, &message, provider_turn.as_deref()),
                        )?);
                    }
                    Ok(events)
                }) {
                    eprintln!("ACP message write failed for {}: {error}", turn.run);
                }
            }
            "turn_item.updated" | "runtime_request.updated" => {
                let (key, tag) = if event.kind.as_str() == "turn_item.updated" {
                    ("turnItem", "turn-item.updated")
                } else {
                    ("runtimeRequest", "runtime-request.updated")
                };
                let Some(mut record) = event.field(key).cloned() else {
                    continue;
                };
                turn.to_app(&mut record);
                if let Err(error) = write(store, turn, |stamp| {
                    Ok(vec![stamp.of_provider_run(tag, record)?])
                }) {
                    eprintln!("ACP {tag} write failed for {}: {error}", turn.run);
                }
            }
            "turn.terminal" => {
                let provider_turn = event
                    .str_field("providerTurnId")
                    .unwrap_or_default()
                    .to_owned();
                let broken = event.str_field("threadDisposition") == Some("broken");
                break match event.str_field("status") {
                    Some("interrupted") => Settle {
                        status: "interrupted",
                        provider_turn,
                        broken,
                        ..Settle::completed()
                    },
                    Some("completed") => Settle {
                        provider_turn,
                        ..Settle::completed()
                    },
                    Some("failed") => Settle::failed(
                        turn,
                        event.field("failure").cloned().unwrap_or_else(|| {
                            provider_failure("unknown", "The provider turn failed.")
                        }),
                        broken,
                        provider_turn,
                        event
                            .field("failureItemOrdinal")
                            .and_then(Value::as_i64)
                            .unwrap_or(turn.turn_ordinal * 100 + 1),
                        abandon(latest_turn.as_ref()),
                    ),
                    other => Settle::failed(
                        turn,
                        provider_failure(
                            "provider_error",
                            &format!(
                                "The provider ended the turn as {}, which this server does not \
                                 settle yet.",
                                other.unwrap_or("unknown")
                            ),
                        ),
                        true,
                        provider_turn,
                        turn.turn_ordinal * 100 + 1,
                        abandon(latest_turn.as_ref()),
                    ),
                };
            }
            _ => {}
        }
    };
    let broken = settled.broken;
    match settle(store, state_dir, turn, settled) {
        Ok(()) => run_ended(state_dir, &turn.thread, &turn.run, false).await,
        Err(error) => eprintln!("ACP run settlement failed for {}: {error}", turn.run),
    }
    if broken {
        runtime.sessions.lock().await.remove(&turn.session);
    }
}

/// A root turn the provider left open, closed with the run
/// (`abandonedProviderTurn`).
fn abandon(latest: Option<&Value>) -> Option<Value> {
    let latest = latest?;
    if matches!(
        field(latest, "status"),
        Some("completed" | "interrupted" | "failed" | "cancelled")
    ) {
        return Some(latest.clone());
    }
    let mut closed = latest.clone();
    closed["status"] = json!("failed");
    closed["completedAt"] = json!(Timestamp::now());
    Some(closed)
}

/// The final assistant item the adapter's reply backs: the adapter raises the
/// message only, so the message-backed item is derived here as the original's
/// adapters raise it.
fn assistant_item(turn: &Turn, message: &Value, provider_turn: Option<&str>) -> Value {
    let id = message["id"].as_str().unwrap_or_default();
    json!({
        "id": format!("turn-item:message:{}", encode_id_component(id)),
        "threadId": turn.thread, "runId": turn.run, "nodeId": turn.root,
        "providerThreadId": turn.app_provider_thread, "providerTurnId": provider_turn,
        "nativeItemRef": null, "parentItemId": null,
        "ordinal": turn.turn_ordinal * 100 + 10,
        "status": "completed", "title": null,
        "startedAt": message["createdAt"], "completedAt": message["updatedAt"],
        "updatedAt": message["updatedAt"],
        "type": "assistant_message", "phase": "final_answer",
        "messageId": id, "text": message["text"], "attachments": [], "streaming": false,
    })
}

/// A write fenced on the run still running its current attempt.
fn write(
    store: &SqliteEngineStore,
    turn: &Turn,
    build: impl FnOnce(&mut Stamp<'_>) -> Result<Vec<DomainEvent>, String>,
) -> Result<(), String> {
    let state = load(store, &turn.thread, vec![])?;
    let attempt = by_id(&state.runs, turn.run.as_str())
        .and_then(|run| field(run, "activeAttemptId"))
        .map(RunAttemptId::new)
        .ok_or("run is gone")?;
    let now = Timestamp::now();
    let mut stamp = Stamp {
        thread: &turn.thread,
        run: &turn.run,
        node: &turn.root,
        instance: &turn.instance,
        driver: &turn.driver,
        at: &now,
        ids: IdAllocator::random(),
    };
    let events = build(&mut stamp)?;
    store
        .write_provider_events(
            &turn.thread,
            Some(&RunFence {
                run: &turn.run,
                attempt: &attempt,
                phase: RunPhase::Running,
            }),
            events,
            &[],
        )
        .map(drop)
        .map_err(|error| error.0)
}

/// `writeFinalRunEvents` under `writeIfRunCurrent(expectedStatus: "running")`.
fn settle(
    store: &SqliteEngineStore,
    state_dir: &Path,
    turn: &Turn,
    settled: Settle,
) -> Result<(), String> {
    let state = load(store, &turn.thread, vec![Some(turn.run.clone())])?;
    let Some(run) = by_id(&state.runs, turn.run.as_str()) else {
        return Ok(());
    };
    if field(run, "status") != Some("running") {
        return Ok(());
    }
    let attempt = by_id(&state.attempts, text(run, "activeAttemptId")?).ok_or("attempt is gone")?;
    let node = by_id(&state.nodes, text(run, "rootNodeId")?).ok_or("root node is gone")?;
    let provider_thread =
        by_id(&state.provider_threads, &turn.app_provider_thread).unwrap_or(&turn.running_thread);
    let scope = text(node, "checkpointScopeId")?.to_owned();
    let completed_at = Timestamp::now();
    let attempt_id = RunAttemptId::new(text(attempt, "id")?);

    let mut finalized_attempt = attempt.clone();
    finalized_attempt["status"] = json!(settled.status);
    finalized_attempt["completedAt"] = json!(completed_at);
    let mut finalized_run = run.clone();
    if let Some(run) = finalized_run.as_object_mut() {
        run.remove("delegatedCompletion");
    }
    finalized_run["status"] = json!(settled.status);
    finalized_run["completedAt"] = json!(completed_at);
    let mut finalized_node = node.clone();
    finalized_node["status"] = json!(settled.status);
    finalized_node["completedAt"] = json!(completed_at);
    finalized_node["checkpointScopeId"] = json!(scope);
    let mut finalized_thread = provider_thread.clone();
    finalized_thread["status"] = json!(if settled.broken { "error" } else { "idle" });
    finalized_thread["updatedAt"] = json!(completed_at);

    let mut stamp = Stamp {
        thread: &turn.thread,
        run: &turn.run,
        node: &turn.root,
        instance: &turn.instance,
        driver: &turn.driver,
        at: &completed_at,
        ids: IdAllocator::random(),
    };
    let mut events = Vec::new();
    if let Some(abandoned) = settled.abandoned {
        events.push(stamp.of_run("provider-turn.updated", abandoned)?);
    }
    events.push(stamp.of_run("run-attempt.updated", finalized_attempt)?);
    if let Some(failure) = settled.failure {
        let class = failure["class"].as_str().unwrap_or_default();
        events.push(stamp.of_run(
            "turn-item.updated",
            json!({
                "id": format!(
                    "turn-item:provider:{}:native-item:{}",
                    encode_id_component(&turn.driver),
                    encode_id_component(&format!("terminal-failure:{}", settled.provider_turn)),
                ),
                "threadId": turn.thread, "runId": turn.run, "nodeId": turn.root,
                "providerThreadId": turn.app_provider_thread,
                "providerTurnId": settled.provider_turn,
                "nativeItemRef": null, "parentItemId": null,
                "ordinal": settled.failure_ordinal,
                "status": "failed",
                "title": if class == "usage_limit" { "Usage limit reached" } else { "Provider error" },
                "startedAt": completed_at, "completedAt": completed_at, "updatedAt": completed_at,
                "type": "error", "failure": failure,
            }),
        )?);
    }
    if settled.status == "interrupted" {
        let prefix = format!(
            "turn-item:run:{}:signal",
            encode_id_component(turn.run.as_str())
        );
        let request = format!("{prefix}:interrupt-request");
        let reason = by_id(&state.turn_items, &request)
            .and_then(|item| field(item, "message"))
            .unwrap_or("Stopped by the provider");
        let ordinal = run["ordinal"]
            .as_u64()
            .and_then(|n| n.checked_mul(100)?.checked_add(98))
            .ok_or("invalid interrupted run ordinal")?;
        events.push(stamp.of_run("turn-item.updated", json!({
            "id": format!("{prefix}:interrupt-result"), "threadId": turn.thread,
            "runId": turn.run, "nodeId": turn.root, "providerThreadId": turn.app_provider_thread,
            "providerTurnId": node["providerTurnId"], "nativeItemRef": null,
            "parentItemId": request, "ordinal": ordinal, "status": "interrupted",
            "title": "Interrupted", "startedAt": completed_at, "completedAt": completed_at,
            "updatedAt": completed_at, "type": "run_interrupt_result", "message": reason,
        }))?);
    }
    events.push(stamp.of_run("run.updated", finalized_run)?);
    events.push(stamp.of_run("node.updated", finalized_node)?);
    events.push(stamp.of_thread("provider-thread.updated", finalized_thread)?);

    let effects = if matches!(settled.status, "completed" | "interrupted") {
        let id = EffectId::new(format!("effect:checkpoint.capture:{}", turn.run));
        vec![PendingEffect {
            command_id: CommandId::new(format!("command:{id}")),
            id,
            thread_id: turn.thread.clone(),
            request: EffectRequest::decode(&json!({
                "type": "checkpoint.capture", "runId": turn.run, "scopeId": scope,
            }))
            .map_err(|error| error.0)?,
            available_at: None,
        }]
    } else {
        Vec::new()
    };
    store
        .write_provider_events(
            &turn.thread,
            Some(&RunFence {
                run: &turn.run,
                attempt: &attempt_id,
                phase: RunPhase::Running,
            }),
            events,
            &effects,
        )
        .map_err(|error| error.0)?;
    if !effects.is_empty() {
        super::effect_worker::wake(state_dir);
    }
    Ok(())
}

/// `ProviderTurnStartService.failStartingRun` with `START_GAVE_UP_MESSAGE`.
fn fail_starting_run(
    store: &SqliteEngineStore,
    thread: &ThreadId,
    run_id: &RunId,
) -> Result<(), String> {
    let state = load(store, thread, vec![Some(run_id.clone())])?;
    let Some(run) = by_id(&state.runs, run_id.as_str()) else {
        return Err(format!("Run {run_id} was not found."));
    };
    let attempt_id = text(run, "activeAttemptId")?;
    let node_id = text(run, "rootNodeId")?;
    if field(run, "status") != Some("starting") {
        return Ok(());
    }
    let attempt = by_id(&state.attempts, attempt_id).ok_or("attempt is gone")?;
    let node = by_id(&state.nodes, node_id).ok_or("root node is gone")?;
    let now = Timestamp::now();
    let instance = ProviderInstanceId::new(text(run, "providerInstanceId")?);
    let root = NodeId::new(node_id);
    let ordinal = state
        .turn_items
        .iter()
        .filter(|item| field(item, "runId") == Some(run_id.as_str()))
        .filter_map(|item| item.get("ordinal").and_then(Value::as_i64))
        .max()
        .unwrap_or(0)
        + 1;
    let mut stamp = Stamp {
        thread,
        run: run_id,
        node: &root,
        instance: &instance,
        driver: "",
        at: &now,
        ids: IdAllocator::random(),
    };
    let finish = |record: &Value| {
        let mut record = record.clone();
        record["status"] = json!("failed");
        record["completedAt"] = json!(now);
        record
    };
    let events = vec![
        stamp.of_run(
            "turn-item.updated",
            json!({
                "id": format!(
                    "turn-item:run:{}:signal:provider-turn-start-failure",
                    encode_id_component(run_id.as_str())
                ),
                "threadId": thread, "runId": run_id, "nodeId": root,
                "providerThreadId": run["providerThreadId"], "providerTurnId": null,
                "nativeItemRef": null, "parentItemId": null, "ordinal": ordinal,
                "status": "failed", "startedAt": now, "completedAt": now, "updatedAt": now,
                "type": "error", "title": "Turn failed to start",
                "failure": provider_failure("unknown", START_GAVE_UP_MESSAGE),
            }),
        )?,
        stamp.of_run("run.updated", finish(run))?,
        stamp.of_run("run-attempt.updated", finish(attempt))?,
        stamp.of_run("node.updated", finish(node))?,
    ];
    store
        .write_provider_events(
            thread,
            Some(&RunFence {
                run: run_id,
                attempt: &RunAttemptId::new(attempt_id),
                phase: RunPhase::Starting,
            }),
            events,
            &[],
        )
        .map(drop)
        .map_err(|error| error.0)
}

/// Only the session that owns this app thread may receive the request. The
/// adapter checks the exact turn id again before acting on the request.
/// Delivery settles the outbox row. Ingestion alone settles the run.
async fn deliver_control(
    runtime: &AcpRuntime,
    store: &SqliteEngineStore,
    outbox: &SqliteOutbox,
    state_dir: &Path,
) -> Stored<bool> {
    let pending = store.read(|sql| {
        let mut stmt = sql.prepare(
            "SELECT effect_id, command_id, thread_id,
                    json_extract(payload_json, '$.providerSessionId'),
                    json_extract(payload_json, '$.providerThreadId'),
                    effect_type='provider-turn.steer'
             FROM orchestration_v2_effect_outbox
             WHERE effect_type IN ('provider-turn.interrupt','provider-turn.steer') AND status='pending'
             ORDER BY rowid",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                EffectId::new(row.get::<_, String>(0)?),
                CommandId::new(row.get::<_, String>(1)?),
                ThreadId::new(row.get::<_, String>(2)?),
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, bool>(5)?,
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    for (effect, command, thread, session_id, app_thread, steer) in pending {
        let (session, mut provider_thread, instance) = {
            let sessions = runtime.sessions.lock().await;
            let Some(live) = sessions.get(&session_id) else {
                continue;
            };
            if live.owner != thread || live.app_thread != app_thread {
                continue;
            }
            (
                Arc::clone(&live.session),
                live.thread.clone(),
                live.instance.clone(),
            )
        };
        let worker_id = uuid::Uuid::new_v4().to_string();
        let request = ClaimRequest {
            worker_id: worker_id.clone(),
            ..Default::default()
        };
        let claimed = if steer {
            outbox
                .claim_scoped_steer(&request, &effect, &command, &thread)
                .await?
        } else {
            outbox
                .claim_scoped_interrupt(&request, &effect, &command, &thread)
                .await?
        };
        let Some(row) = claimed else {
            continue;
        };
        let payload = row.request.to_wire();
        if payload["providerSessionId"] != session_id || payload["providerThreadId"] != app_thread {
            outbox
                .fail(&row.id, &worker_id, "Turn control target changed")
                .await?;
            return Ok(true);
        }
        provider_thread["status"] = json!("active");
        let delivered = if steer {
            let input = steer_input(store, &row, &instance, provider_thread);
            let Ok(input) = input else {
                if let Some(run) = steer_recovery::recover(store, &row, false).await {
                    outbox.succeed(&row.id, &worker_id).await?;
                    run_ended(state_dir, &thread, &run, false).await;
                    return Ok(true);
                }
                outbox
                    .fail(
                        &row.id,
                        &worker_id,
                        "Steering message or active turn no longer matches",
                    )
                    .await?;
                return Ok(true);
            };
            session.steer_turn(input).await
        } else {
            let input = super::provider::InterruptInput {
                provider_thread,
                provider_turn_id: super::ids::ProviderTurnId::new(
                    payload["providerTurnId"].as_str().unwrap_or_default(),
                ),
                rest: Map::new(),
            };
            session.interrupt_turn(input).await
        };
        match delivered {
            Ok(()) => { outbox.succeed(&row.id, &worker_id).await?; }
            Err(error) if steer && error.tag == "ProviderAdapterSteerDeclinedError" => {
                if let Some(run) = steer_recovery::recover(store, &row, true).await {
                    outbox.succeed(&row.id, &worker_id).await?;
                    run_ended(state_dir, &thread, &run, false).await;
                } else {
                    outbox.fail(&row.id, &worker_id, &error.message).await?;
                }
            }
            Err(error) => { outbox.fail(&row.id, &worker_id, &error.message).await?; }
        };
        return Ok(true);
    }
    Ok(false)
}

/// Read the message and verify its target in one snapshot. A queued message
/// promoted into a different turn must never reach a later turn on the same
/// provider session. Never deliver an ordinary user prompt as a steer.
fn steer_input(
    store: &SqliteEngineStore,
    row: &super::outbox::EffectRow,
    instance: &ProviderInstanceId,
    provider_thread: Value,
) -> Result<super::provider::SteerInput, String> {
    let payload = row.request.to_wire();
    let turn = text(&payload, "providerTurnId")?;
    let message_id = text(&payload, "messageId")?;
    let app_thread = text(&payload, "providerThreadId")?;
    let session = text(&payload, "providerSessionId")?;
    let (run, raw): (String, String) = store.read(|sql| {
        Ok(sql.query_row(
            "SELECT r.run_id, m.payload_json
             FROM orchestration_v2_projection_messages m
             JOIN orchestration_v2_projection_threads app ON app.thread_id=m.thread_id
               AND app.archived_at IS NULL AND app.deleted_at IS NULL
               AND json_extract(app.payload_json,'$.activeRunId')=m.run_id
             JOIN orchestration_v2_projection_runs r ON r.run_id=m.run_id
               AND r.thread_id=m.thread_id AND r.provider_thread_id=?3
               AND r.provider_instance_id=?4 AND r.status='running'
               AND json_extract(r.payload_json,'$.rootNodeId')=m.node_id
             JOIN orchestration_v2_projection_provider_threads pt ON pt.thread_id=r.thread_id
               AND pt.provider_thread_id=r.provider_thread_id AND pt.provider_session_id=?5
               AND pt.status='active' AND pt.provider_instance_id=r.provider_instance_id
             JOIN orchestration_v2_projection_run_attempts a ON a.thread_id=r.thread_id
               AND a.run_id=r.run_id AND a.status='running'
               AND a.attempt_id=json_extract(r.payload_json,'$.activeAttemptId')
               AND a.provider_thread_id=pt.provider_thread_id AND a.root_node_id=m.node_id
             JOIN orchestration_v2_projection_provider_turns t ON t.thread_id=r.thread_id
               AND t.provider_thread_id=pt.provider_thread_id AND t.provider_turn_id=?6
               AND t.run_attempt_id=a.attempt_id
               AND t.node_id=m.node_id AND t.status='running'
             JOIN orchestration_v2_projection_turn_items i ON i.thread_id=r.thread_id
               AND i.run_id=r.run_id AND i.node_id=m.node_id AND i.type='user_message'
               AND i.provider_thread_id=pt.provider_thread_id AND i.provider_turn_id=t.provider_turn_id
               AND json_extract(i.payload_json,'$.messageId')=m.message_id
               AND json_extract(i.payload_json,'$.inputIntent') IN ('steer','promoted_queued_to_steer')
             WHERE m.message_id=?1 AND m.thread_id=?2 AND m.role='user' AND m.streaming=0",
            rusqlite::params![message_id, row.thread_id.as_str(), app_thread, instance.as_str(), session, turn],
            |record| Ok((record.get(0)?, record.get(1)?)),
        )?)
    }).map_err(|error| error.0)?;
    let message: Value = serde_json::from_str(&raw).map_err(|error| error.to_string())?;
    if message["id"] != message_id
        || message["threadId"] != row.thread_id.as_str()
        || message["runId"] != run
        || message["role"] != "user"
        || message.get("delegatedCompletion").is_some()
        || message.get("notification").is_some()
        || !message["senderThreadId"].is_null()
        || message["context"]["records"]
            .as_array()
            .is_some_and(|r| !r.is_empty())
    {
        return Err("Unsupported steering message".into());
    }
    let mut prompt = json!({
        "messageId": message_id,
        "text": text(&message, "text")?,
        "attachments": message["attachments"],
        "createdBy": message["createdBy"],
        "creationSource": message["creationSource"],
    });
    if let Some(task) = message
        .get("scheduledTaskId")
        .filter(|task| !task.is_null())
    {
        prompt["scheduledTaskId"] = task.clone();
    }
    let mut rest = Map::new();
    if let Some(model) = payload.get("modelSelection") {
        rest.insert("modelSelection".into(), model.clone());
    }
    Ok(super::provider::SteerInput {
        thread_id: row.thread_id.clone(),
        run_id: RunId::new(run),
        provider_thread,
        provider_turn_id: super::ids::ProviderTurnId::new(turn),
        message: prompt,
        rest,
    })
}
