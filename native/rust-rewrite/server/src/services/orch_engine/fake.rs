//! A scripted provider adapter, for the engine's own tests.
//!
//! The wave's headline check is ORCH-TURN's `tests/orch_e2e_turn.rs`: register
//! this adapter, dispatch a `thread.create` with an `initialMessage`, let the
//! outbox worker run, feed a scripted event stream, and assert the committed
//! sequence. No network, no real binary, no credentials, which is why the fake
//! lives here rather than in any slice: several slices need it and none may
//! edit another's file.
//!
//! The fake is two things. A `Vec<AdapterEvent>` it publishes when the engine
//! starts a turn, and a log of the calls the engine made, so a test asserts
//! what the engine asked the provider to do as well as what it committed.
//!
//! Not `#[cfg(test)]`: an integration test in `server/tests/` is a separate
//! crate and only sees this crate's public API. The cost is a few hundred
//! bytes of unused code in the server binary, which is the same trade
//! `fixture_acp_peer.rs` already makes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tokio::sync::broadcast;

use super::command::ServerCommand;
use super::effect::PendingEffect;
use super::event::{DomainEvent, EventQuery, StoredEvent};
use super::ids::{CommandId, ProviderInstanceId, ProviderSessionId, ThreadId, Timestamp};
use super::provider::{
    Adapted, AdapterError, AdapterEvent, ApplyModelSelectionInput, ApplyTitleInput,
    EnsureThreadInput, ForkInput, InterruptInput, OpenSessionInput, ProviderAdapter,
    ProviderCapabilities, ProviderSession, ProviderSessionRecord, ProviderThreadRecord,
    ReadSnapshotInput, ResumeThreadInput, RollbackInput, RuntimeRequestResponseInput,
    SelectionTransitionInput, SelectionTransitionPlan, SteerInput, ThreadSnapshot, TurnInput,
};
use super::state::{StateFilter, ThreadState};
use super::store::{BoxFut, CommandReceipt, CommitInput, Committed, ReceiptStatus, Store, Stored};

/// One call the engine made, with the arguments a test asserts on.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Call {
    pub name: &'static str,
    pub arguments: Value,
}

/// What the engine asked of a fake session, in order.
#[derive(Clone, Default)]
pub struct CallLog(Arc<Mutex<Vec<Call>>>);

impl CallLog {
    pub fn record(&self, name: &'static str, arguments: Value) {
        if let Ok(mut calls) = self.0.lock() {
            calls.push(Call { name, arguments });
        }
    }

    pub fn calls(&self) -> Vec<Call> {
        self.0.lock().map(|calls| calls.clone()).unwrap_or_default()
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.calls().into_iter().map(|call| call.name).collect()
    }
}

/// An adapter whose every session replays one script.
pub struct FakeAdapter {
    instance_id: ProviderInstanceId,
    driver: String,
    capabilities: ProviderCapabilities,
    script: Vec<AdapterEvent>,
    calls: CallLog,
}

impl FakeAdapter {
    pub fn new(instance_id: impl Into<String>, driver: impl Into<String>) -> Self {
        Self {
            instance_id: ProviderInstanceId::new(instance_id),
            driver: driver.into(),
            capabilities: Map::new(),
            script: Vec::new(),
            calls: CallLog::default(),
        }
    }

    /// The events every session this adapter opens publishes once the engine
    /// starts a turn on it.
    pub fn with_script(mut self, script: Vec<AdapterEvent>) -> Self {
        self.script = script;
        self
    }

    pub fn with_capabilities(mut self, capabilities: ProviderCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Open a one-turn generated session that publishes only Running at Start.
    /// The returned feed has the exact same broadcaster as the session.
    pub(crate) async fn open_with_feed(
        &self,
        input: OpenSessionInput,
    ) -> Adapted<(Arc<dyn ProviderSession>, FakeTurnFeed)> {
        let [running] = self.script.as_slice() else {
            return Err(feed_error());
        };
        let record = running.field("providerTurn").ok_or_else(feed_error)?;
        let provider_turn = record["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(feed_error)?;
        let provider_thread = record["providerThreadId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(feed_error)?;
        if running.kind.as_str() != "provider_turn.updated"
            || running.str_field("driver") != Some(self.driver.as_str())
            || running.str_field("threadId") != Some(input.thread_id.as_str())
            || record["status"] != "running"
            || record.get("completedAt") != Some(&Value::Null)
        {
            return Err(feed_error());
        }
        let state = Arc::new(Mutex::new(DeferredTurn {
            phase: FeedPhase::Idle,
            thread: input.thread_id.clone(),
            provider_thread: provider_thread.into(),
            provider_turn: provider_turn.into(),
            run: None,
        }));
        let mut session = self.make_session(input);
        session.deferred = Some(Arc::clone(&state));
        let feed = FakeTurnFeed {
            state,
            driver: self.driver.clone(),
            events: session.events.clone(),
        };
        Ok((Arc::new(session), feed))
    }

    fn make_session(&self, input: OpenSessionInput) -> FakeSession {
        self.calls.record(
            "open_session",
            json!({"threadId": input.thread_id, "providerSessionId": input.provider_session_id}),
        );
        FakeSession::new(
            input.provider_session_id,
            self.driver.clone(),
            self.script.clone(),
            self.calls.clone(),
        )
    }

    /// The log this adapter's sessions write to, taken before the adapter is
    /// put behind an `Arc<dyn ProviderAdapter>`.
    pub fn calls(&self) -> CallLog {
        self.calls.clone()
    }
}

impl ProviderAdapter for FakeAdapter {
    fn instance_id(&self) -> &ProviderInstanceId {
        &self.instance_id
    }

    fn driver(&self) -> &str {
        &self.driver
    }

    fn capabilities(&self) -> BoxFut<'_, Adapted<ProviderCapabilities>> {
        Box::pin(async move { Ok(self.capabilities.clone()) })
    }

    fn plan_selection_transition<'a>(
        &'a self,
        input: SelectionTransitionInput,
    ) -> BoxFut<'a, Adapted<SelectionTransitionPlan>> {
        Box::pin(async move {
            self.calls
                .record("plan_selection_transition", json!(input.next));
            Ok(SelectionTransitionPlan { body: Map::new() })
        })
    }

    fn open_session<'a>(
        &'a self,
        input: OpenSessionInput,
    ) -> BoxFut<'a, Adapted<Arc<dyn ProviderSession>>> {
        Box::pin(async move { Ok(Arc::new(self.make_session(input)) as Arc<dyn ProviderSession>) })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FeedPhase {
    Idle,
    Running,
    Settled,
}

struct DeferredTurn {
    phase: FeedPhase,
    thread: ThreadId,
    provider_thread: String,
    provider_turn: String,
    run: Option<String>,
}

/// Private, one-shot producer for the exact generated fake session.
pub(crate) struct FakeTurnFeed {
    state: Arc<Mutex<DeferredTurn>>,
    driver: String,
    events: broadcast::Sender<AdapterEvent>,
}

impl FakeTurnFeed {
    pub(crate) fn emit_terminal(&mut self, frames: Vec<AdapterEvent>) -> Adapted<()> {
        let [message, observation, terminal] = frames.as_slice() else {
            return Err(feed_error());
        };
        let mut state = self.state.lock().map_err(|_| feed_error())?;
        let reply = message.field("message").ok_or_else(feed_error)?;
        let turn = observation.field("providerTurn").ok_or_else(feed_error)?;
        if state.phase != FeedPhase::Running
            || message.kind.as_str() != "message.updated"
            || observation.kind.as_str() != "provider_turn.updated"
            || terminal.kind.as_str() != "turn.terminal"
            || frames
                .iter()
                .any(|frame| frame.str_field("driver") != Some(self.driver.as_str()))
            || reply["threadId"] != state.thread.as_str()
            || reply["runId"].as_str() != state.run.as_deref()
            || reply["role"] != "assistant"
            || reply["streaming"] != false
            || !reply["text"]
                .as_str()
                .is_some_and(|text| !text.is_empty() && text.len() <= 64 * 1024)
            || observation.str_field("threadId") != Some(state.thread.as_str())
            || turn["id"] != state.provider_turn
            || turn["providerThreadId"] != state.provider_thread
            || turn["status"] != "completed"
            || !turn["completedAt"].as_str().is_some_and(|at| {
                at.len() <= 35 && at.ends_with('Z') && at.parse::<jiff::Timestamp>().is_ok()
            })
            || terminal.str_field("providerThreadId") != Some(state.provider_thread.as_str())
            || terminal.str_field("providerTurnId") != Some(state.provider_turn.as_str())
            || terminal.str_field("status") != Some("completed")
            || terminal.str_field("threadDisposition") != Some("reusable")
            || terminal.body.get("failure") != Some(&Value::Null)
            || self.events.receiver_count() == 0
        {
            return Err(feed_error());
        }
        // A lost receiver can still race sending. Never re-send a partial
        // batch; the consumer insists on the whole exact sequence.
        state.phase = FeedPhase::Settled;
        for frame in frames {
            self.events.send(frame).map_err(|_| feed_error())?;
        }
        Ok(())
    }
}

fn feed_error() -> AdapterError {
    AdapterError::new("FakeTurnFeedError", "generated fake turn feed rejected")
}

pub struct FakeSession {
    record: ProviderSessionRecord,
    script: Vec<AdapterEvent>,
    calls: CallLog,
    events: broadcast::Sender<AdapterEvent>,
    deferred: Option<Arc<Mutex<DeferredTurn>>>,
}

impl FakeSession {
    fn new(
        id: ProviderSessionId,
        driver: String,
        script: Vec<AdapterEvent>,
        calls: CallLog,
    ) -> Self {
        // Wide enough that a test's script never drops a frame before the
        // engine subscribes.
        let (events, _) = broadcast::channel(256);
        Self {
            record: json!({"id": id, "driver": driver, "status": "ready"}),
            script,
            calls,
            events,
            deferred: None,
        }
    }

    /// Publishes the script. A test calls this itself when it wants to
    /// control the moment, and `start_turn` calls it otherwise.
    pub fn play(&self) {
        for event in &self.script {
            let _ = self.events.send(event.clone());
        }
    }
}

impl ProviderSession for FakeSession {
    fn provider_session(&self) -> &ProviderSessionRecord {
        &self.record
    }

    fn subscribe(&self) -> broadcast::Receiver<AdapterEvent> {
        self.events.subscribe()
    }

    fn ensure_thread<'a>(
        &'a self,
        input: EnsureThreadInput,
    ) -> BoxFut<'a, Adapted<ProviderThreadRecord>> {
        Box::pin(async move {
            self.calls
                .record("ensure_thread", json!({"threadId": input.thread_id}));
            Ok(json!({
                "id": format!("provider-thread:{}", input.thread_id),
                "appThreadId": input.thread_id,
                "status": "ready",
            }))
        })
    }

    fn resume_thread<'a>(
        &'a self,
        input: ResumeThreadInput,
    ) -> BoxFut<'a, Adapted<ProviderThreadRecord>> {
        Box::pin(async move {
            self.calls
                .record("resume_thread", input.provider_thread.clone());
            Ok(input.provider_thread)
        })
    }

    fn start_turn<'a>(&'a self, input: TurnInput) -> BoxFut<'a, Adapted<()>> {
        Box::pin(async move {
            let mut deferred = self
                .deferred
                .as_ref()
                .map(|state| state.lock().map_err(|_| feed_error()))
                .transpose()?;
            if let Some(state) = deferred.as_mut() {
                if state.phase != FeedPhase::Idle
                    || state.thread != input.thread_id
                    || input.provider_thread["id"] != state.provider_thread
                {
                    return Err(feed_error());
                }
                state.run = Some(input.run_id.to_string());
            }
            self.calls.record(
                "start_turn",
                json!({"threadId": input.thread_id, "runId": input.run_id}),
            );
            self.play();
            if let Some(state) = deferred.as_mut() {
                state.phase = FeedPhase::Running;
            }
            Ok(())
        })
    }

    fn steer_turn<'a>(&'a self, input: SteerInput) -> BoxFut<'a, Adapted<()>> {
        Box::pin(async move {
            self.calls.record(
                "steer_turn",
                json!({"runId": input.run_id, "providerTurnId": input.provider_turn_id}),
            );
            Ok(())
        })
    }

    fn interrupt_turn<'a>(&'a self, input: InterruptInput) -> BoxFut<'a, Adapted<()>> {
        Box::pin(async move {
            if let Some(state) = &self.deferred {
                let mut state = state.lock().map_err(|_| feed_error())?;
                if state.phase != FeedPhase::Running
                    || input.provider_turn_id.as_str() != state.provider_turn
                    || input.provider_thread["id"] != state.provider_thread
                {
                    return Err(feed_error());
                }
                state.phase = FeedPhase::Settled;
            }
            self.calls.record(
                "interrupt_turn",
                json!({"providerTurnId": input.provider_turn_id}),
            );
            Ok(())
        })
    }

    fn respond_to_runtime_request<'a>(
        &'a self,
        input: RuntimeRequestResponseInput,
    ) -> BoxFut<'a, Adapted<()>> {
        Box::pin(async move {
            self.calls.record(
                "respond_to_runtime_request",
                json!({"requestId": input.request_id}),
            );
            Ok(())
        })
    }

    fn read_thread_snapshot<'a>(
        &'a self,
        input: ReadSnapshotInput,
    ) -> BoxFut<'a, Adapted<ThreadSnapshot>> {
        Box::pin(async move {
            self.calls
                .record("read_thread_snapshot", input.provider_thread.clone());
            Ok(ThreadSnapshot {
                provider_thread: input.provider_thread,
                messages: Vec::new(),
                runtime_requests: Vec::new(),
                rest: Map::new(),
            })
        })
    }

    fn rollback_thread<'a>(&'a self, input: RollbackInput) -> BoxFut<'a, Adapted<ThreadSnapshot>> {
        Box::pin(async move {
            self.calls
                .record("rollback_thread", input.provider_thread.clone());
            Ok(ThreadSnapshot {
                provider_thread: input.provider_thread,
                messages: Vec::new(),
                runtime_requests: Vec::new(),
                rest: Map::new(),
            })
        })
    }

    fn fork_thread<'a>(&'a self, input: ForkInput) -> BoxFut<'a, Adapted<ProviderThreadRecord>> {
        Box::pin(async move {
            self.calls.record(
                "fork_thread",
                json!({"targetThreadId": input.target_thread_id}),
            );
            Ok(json!({
                "id": format!("provider-thread:{}", input.target_thread_id),
                "appThreadId": input.target_thread_id,
                "status": "ready",
            }))
        })
    }

    fn apply_model_selection<'a>(
        &'a self,
        input: ApplyModelSelectionInput,
    ) -> Option<BoxFut<'a, Adapted<()>>> {
        Some(Box::pin(async move {
            self.calls
                .record("apply_model_selection", json!(input.model_selection));
            Ok(())
        }))
    }

    fn apply_thread_title<'a>(&'a self, input: ApplyTitleInput) -> Option<BoxFut<'a, Adapted<()>>> {
        Some(Box::pin(async move {
            self.calls.record("apply_thread_title", json!(input.title));
            Ok(())
        }))
    }
}

/// Builds one scripted event from a `type` and a body, for a test's script.
pub fn event(kind: &str, body: Value) -> AdapterEvent {
    let mut payload = body.as_object().cloned().unwrap_or_default();
    payload.insert("type".to_owned(), json!(kind));
    AdapterEvent::decode(&Value::Object(payload))
        .unwrap_or_else(|error| panic!("scripted adapter event `{kind}`: {}", error.0))
}

/// An event log, a receipt table and an effect queue in memory.
///
/// `services/orchestration` owns the sqlite store, and a bridge will satisfy
/// [`Store`] from it. Every Stage-B slice's test still needs a store it can
/// seed and inspect, and an integration test only sees this crate's public
/// API, so the fake lives here rather than nine times over in nine test files
/// that may not edit each other.
///
/// It is the real write path, not a stub: [`commit`](Store::commit) assigns
/// sequences, refuses a second commit of one command id, and folds each
/// committed event into the projection it answers `load_state` from. That is
/// what makes `commit::commit_command`'s idempotency testable without sqlite.
#[derive(Default)]
pub struct MemoryStore {
    log: Mutex<Vec<StoredEvent>>,
    receipts: Mutex<BTreeMap<String, CommandReceipt>>,
    effects: Mutex<Vec<PendingEffect>>,
    cancelled: Mutex<Vec<(ThreadId, String)>>,
    committed: Mutex<Option<broadcast::Sender<Arc<StoredEvent>>>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every event committed so far, oldest first.
    pub fn events(&self) -> Vec<StoredEvent> {
        self.log.lock().map(|log| log.clone()).unwrap_or_default()
    }

    /// The outbox rows a commit enqueued, in order.
    pub fn enqueued(&self) -> Vec<PendingEffect> {
        self.effects
            .lock()
            .map(|effects| effects.clone())
            .unwrap_or_default()
    }

    /// The `(thread, effect type)` pairs a plan's `cancel_unsettled` cancelled.
    pub fn cancellations(&self) -> Vec<(ThreadId, String)> {
        self.cancelled
            .lock()
            .map(|cancelled| cancelled.clone())
            .unwrap_or_default()
    }

    /// Appends events without a command, for a test that wants a seeded
    /// aggregate rather than a dispatch that built one.
    pub fn seed(&self, events: &[DomainEvent]) {
        let mut log = self.log.lock().expect("the log");
        for event in events {
            let sequence = log.len() as u64 + 1;
            log.push(StoredEvent {
                sequence,
                command_id: None,
                event: event.clone(),
            });
        }
    }

    fn sequence(&self) -> u64 {
        self.log.lock().map(|log| log.len() as u64).unwrap_or(0)
    }
}

impl Store for MemoryStore {
    fn load_state<'a>(
        &'a self,
        thread: &'a ThreadId,
        _filter: &'a StateFilter,
    ) -> BoxFut<'a, Stored<ThreadState>> {
        // The filter only narrows what is read, so ignoring it answers a
        // superset: correct for a decider, and the one place this store is
        // less than the sqlite one.
        Box::pin(async move {
            let log = self.log.lock().expect("the log");
            Ok(super::projector::fold(
                log.iter()
                    .filter(|stored| stored.event.thread_id() == thread)
                    .cloned(),
            ))
        })
    }

    fn latest_sequence<'a>(&'a self, thread: Option<&'a ThreadId>) -> BoxFut<'a, Stored<u64>> {
        Box::pin(async move {
            let log = self.log.lock().expect("the log");
            Ok(log
                .iter()
                .filter(|stored| thread.is_none_or(|id| stored.event.thread_id() == id))
                .map(|stored| stored.sequence)
                .max()
                .unwrap_or(0))
        })
    }

    fn read_events<'a>(&'a self, query: &'a EventQuery) -> BoxFut<'a, Stored<Vec<StoredEvent>>> {
        Box::pin(async move {
            let log = self.log.lock().expect("the log");
            let mut rows: Vec<StoredEvent> = log
                .iter()
                .filter(|stored| stored.sequence > query.after_sequence)
                .filter(|stored| {
                    query
                        .through_sequence
                        .is_none_or(|through| stored.sequence <= through)
                })
                .filter(|stored| {
                    query
                        .thread_id
                        .as_ref()
                        .is_none_or(|id| stored.event.thread_id() == id)
                })
                .filter(|stored| {
                    query
                        .command_id
                        .as_ref()
                        .is_none_or(|id| stored.command_id.as_ref() == Some(id))
                })
                .filter(|stored| {
                    query
                        .event_type
                        .as_deref()
                        .is_none_or(|kind| stored.event.kind.as_str() == kind)
                })
                .cloned()
                .collect();
            if let Some(limit) = query.limit {
                rows.truncate(limit as usize);
            }
            Ok(rows)
        })
    }

    fn receipt<'a>(&'a self, id: &'a CommandId) -> BoxFut<'a, Stored<Option<CommandReceipt>>> {
        Box::pin(async move {
            let receipts = self.receipts.lock().expect("the receipts");
            Ok(receipts.get(id.as_str()).cloned())
        })
    }

    fn reject<'a>(
        &'a self,
        command: &'a ServerCommand,
        accepted_at: Timestamp,
        detail: &'a str,
    ) -> BoxFut<'a, Stored<()>> {
        Box::pin(async move {
            let sequence = self.sequence();
            let mut receipts = self.receipts.lock().expect("the receipts");
            receipts
                .entry(command.command_id().to_string())
                .or_insert(CommandReceipt {
                    command_id: command.command_id().clone(),
                    thread_id: command.thread_id().clone(),
                    command_type: command.type_tag().to_owned(),
                    accepted_at,
                    result_sequence: sequence,
                    status: ReceiptStatus::Rejected,
                    error: Some(detail.to_owned()),
                });
            Ok(())
        })
    }

    fn commit<'a>(&'a self, input: CommitInput<'a>) -> BoxFut<'a, Stored<Committed>> {
        Box::pin(async move {
            let command = input.command;
            let mut log = self.log.lock().expect("the log");
            let mut receipts = self.receipts.lock().expect("the receipts");
            // The receipt is the idempotency key, inserted in the same
            // critical section as the events, so a second dispatch of one
            // command id appends nothing.
            if let Some(receipt) = receipts.get(command.command_id().as_str()) {
                return Ok(Committed {
                    committed: false,
                    sequence: receipt.result_sequence,
                    stored_events: Vec::new(),
                });
            }
            let mut stored_events = Vec::new();
            for event in input.events {
                let sequence = log.len() as u64 + 1;
                let stored = StoredEvent {
                    sequence,
                    command_id: Some(command.command_id().clone()),
                    event: event.clone(),
                };
                log.push(stored.clone());
                stored_events.push(stored);
            }
            // A plan that writes nothing still takes the log's current
            // sequence, so a replayed command answers the same number.
            let sequence = log.len() as u64;
            receipts.insert(
                command.command_id().to_string(),
                CommandReceipt {
                    command_id: command.command_id().clone(),
                    thread_id: command.thread_id().clone(),
                    command_type: command.type_tag().to_owned(),
                    accepted_at: input.accepted_at,
                    result_sequence: sequence,
                    status: ReceiptStatus::Accepted,
                    error: None,
                },
            );
            if let Some(cancel) = input.cancel_unsettled {
                let mut cancelled = self.cancelled.lock().expect("the cancellations");
                let mut queued = self.effects.lock().expect("the effects");
                for kind in &cancel.effect_kinds {
                    cancelled.push((command.thread_id().clone(), kind.as_str().to_owned()));
                    queued.retain(|effect| {
                        effect.thread_id != *command.thread_id() || effect.request.kind != *kind
                    });
                }
            }
            if !input.effects.is_empty() {
                let mut queued = self.effects.lock().expect("the effects");
                for effect in input.effects {
                    // The original's effect ids are deterministic, so a
                    // replayed command converges on one row.
                    if !queued.iter().any(|row| row.id == effect.id) {
                        queued.push(effect.clone());
                    }
                }
            }
            drop(receipts);
            drop(log);
            if let Some(sender) = self.committed.lock().expect("the channel").as_ref() {
                for stored in &stored_events {
                    let _ = sender.send(Arc::new(stored.clone()));
                }
            }
            Ok(Committed {
                committed: true,
                sequence,
                stored_events,
            })
        })
    }

    fn subscribe_committed(&self) -> broadcast::Receiver<Arc<StoredEvent>> {
        let mut channel = self.committed.lock().expect("the channel");
        let sender = channel.get_or_insert_with(|| broadcast::channel(256).0);
        sender.subscribe()
    }
}

#[cfg(test)]
mod deferred_feed_tests {
    use super::*;

    fn adapter() -> FakeAdapter {
        FakeAdapter::new("fake", "acp").with_script(vec![event(
            "provider_turn.updated",
            json!({"driver":"acp","threadId":"thread","providerTurn":{
                "id":"provider-turn", "providerThreadId":"provider-thread",
                "status":"running","completedAt":null}}),
        )])
    }

    fn open() -> OpenSessionInput {
        OpenSessionInput {
            thread_id: ThreadId::new("thread"),
            provider_session_id: ProviderSessionId::new("session"),
            model_selection: Map::new(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        }
    }

    fn start_input() -> TurnInput {
        TurnInput {
            thread_id: ThreadId::new("thread"),
            run_id: super::super::ids::RunId::new("run"),
            run_ordinal: 1,
            provider_turn_ordinal: 1,
            attempt_id: super::super::ids::RunAttemptId::new("attempt"),
            root_node_id: super::super::ids::NodeId::new("root"),
            app_thread: Value::Null,
            provider_thread: json!({"id":"provider-thread"}),
            message: Value::Null,
            model_selection: Map::new(),
            runtime_policy: Map::new(),
            rest: Map::new(),
        }
    }

    fn completed_frames() -> Vec<AdapterEvent> {
        vec![
            event(
                "message.updated",
                json!({"driver":"acp","message":{
                    "threadId":"thread","runId":"run","role":"assistant","streaming":false,"text":"reply"
                }}),
            ),
            event(
                "provider_turn.updated",
                json!({"driver":"acp","threadId":"thread","providerTurn":{
                    "id":"provider-turn", "providerThreadId":"provider-thread",
                    "status":"completed","completedAt":"2026-12-07T02:31:00.000Z"
                }}),
            ),
            event(
                "turn.terminal",
                json!({
                    "driver":"acp","providerThreadId":"provider-thread","providerTurnId":"provider-turn",
                    "status":"completed","threadDisposition":"reusable","failure":null
                }),
            ),
        ]
    }

    #[tokio::test]
    async fn deferred_completion_is_one_shot_and_requires_the_exact_running_session() {
        let adapter = adapter();
        let (session, mut feed) = adapter.open_with_feed(open()).await.unwrap();
        let (other, _) = adapter.open_with_feed(open()).await.unwrap();
        let mut rx = session.subscribe();
        let mut other_rx = other.subscribe();
        assert!(feed.emit_terminal(completed_frames()).is_err());
        session.start_turn(start_input()).await.unwrap();
        assert_eq!(
            rx.try_recv().unwrap().kind.as_str(),
            "provider_turn.updated"
        );
        assert!(rx.try_recv().is_err());

        let mut wrong = completed_frames();
        wrong[2]
            .body
            .insert("providerTurnId".into(), json!("unrelated"));
        assert!(feed.emit_terminal(wrong).is_err());
        assert!(rx.try_recv().is_err());
        let frames = completed_frames();
        feed.emit_terminal(frames.clone()).unwrap();
        for expected in frames {
            assert_eq!(rx.try_recv().unwrap(), expected);
        }
        assert!(feed.emit_terminal(completed_frames()).is_err());
        assert!(other_rx.try_recv().is_err());
        assert!(session.start_turn(start_input()).await.is_err());
    }

    #[tokio::test]
    async fn interrupt_closes_the_same_terminal_feed() {
        let (session, mut feed) = adapter().open_with_feed(open()).await.unwrap();
        let mut rx = session.subscribe();
        session.start_turn(start_input()).await.unwrap();
        let interrupt = || InterruptInput {
            provider_thread: json!({"id":"provider-thread"}),
            provider_turn_id: super::super::ids::ProviderTurnId::new("provider-turn"),
            rest: Map::new(),
        };
        session.interrupt_turn(interrupt()).await.unwrap();
        assert!(session.interrupt_turn(interrupt()).await.is_err());
        assert!(feed.emit_terminal(completed_frames()).is_err());
        assert_eq!(
            rx.try_recv().unwrap().kind.as_str(),
            "provider_turn.updated"
        );
        assert!(rx.try_recv().is_err());
    }
}
