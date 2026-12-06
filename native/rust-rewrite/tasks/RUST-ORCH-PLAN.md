# RUST-ORCH-PLAN: porting the chat engine

ID `ORCHPLAN`. Base `86a945cba675bb4c1546b0523f40e3118dc06645` (`rust-rewrite`, waves 1
and 2 merged). Pinned original: `manpreets-code` at
`02d727552763da9f5440b9c96271f8152dae2454`.

Goal: a full Rust port of t3code with 95% UI and server parity. The smallest change
that moves that goal now is the write side of the chat engine: turn the nine remaining
`orchestration.*` methods, `workflows.answer/resume/cancel`, `threadHandoff.*` and the
run/effect machinery behind them into Rust that a swarm of nine workers can build in
parallel without touching each other's files.

This document is the plan only. It contains type sketches, no implementation.

## 0. What is left, measured

| Area | Original | Non-test lines |
| --- | --- | --- |
| Engine | `apps/server/src/orchestration-v2/**` | 115,346 (`Orchestrator.ts` alone 18,647) |
| Per-driver adapters | `orchestration-v2/Adapters/**` | 27,500 of the above (Claude 16,533, Codex 10,209) |
| Provider host | `apps/server/src/provider/**` | 32,237 |
| Workflows | `apps/server/src/workflows/**` | 9,003 |
| Text generation | `apps/server/src/textGeneration/**` | 2,534 |
| Checkpointing | `apps/server/src/checkpointing/**` | 838 |

Contract surface the port has to satisfy, counted from
`packages/contracts/src/orchestrationV2.ts`:

- 59 client commands (`OrchestrationV2Command`, line 3436) plus 21 server-only commands
  (`OrchestrationV2InternalCommand`, line 3988). 80 variants.
- 50 domain event types in 24 union members (`OrchestrationV2DomainEvent`, line 2302);
  one member carries 25 `thread.*` literals over the same `AppThread` payload.
- 23 turn-item types (`OrchestrationV2TurnItem`, line 2014).
- 18 effect requests (`OrchestrationEffectRequestV2`,
  `apps/server/src/orchestration-v2/EffectOutbox.ts` line 36), split 11 replay-safe
  after process loss and 7 process-bound.
- 17 provider adapter event types in 18 union members (`ProviderAdapterV2Event`,
  `packages/provider-core/src/server/ProviderAdapter.ts` line 101); `turn.terminal`
  has a success member and a failure member.

Methods in scope for the next wave, with the scope each one requires
(`apps/server/src/auth/RpcAuthorization.ts` lines 47-113):

| Method | Scope | Handler in `apps/server/src/ws.ts` |
| --- | --- | --- |
| `orchestration.dispatchCommand` | `orchestration:operate` | 1995 |
| `orchestration.launchThread` | `orchestration:operate` | 2183 |
| `orchestration.forceStopThread` | `orchestration:operate` | 2048 |
| `orchestration.stopWorkflow` | `orchestration:operate` | 2047 |
| `orchestration.subscribeThread` | `orchestration:read` | 2311 |
| `orchestration.subscribeShell` | `orchestration:read` | 2309 |
| `orchestration.subscribeCommandOutput` | `orchestration:read` | 2318 |
| `orchestration.subscribePromptSuggestion` | `orchestration:read` | 2324 |
| `orchestration.searchThreadStream` | `orchestration:read` | 2089 |
| `workflows.answer` / `.resume` / `.cancel` | `orchestration:operate` | 2344 / 2357 / 2359 |
| `threadHandoff.options` | `orchestration:read` | 2833 |
| `threadHandoff.start` / `.cancel` / `.adopt` | `orchestration:operate` | 2838 / 2847 / 2842 |

`provider.*` (18 tags, `packages/contracts/src/rpc.ts` lines 541-558) is Dot's lane
(RUST-ACP-01) and appears here only as the seam in section 2.

`dispatchCommand` and `launchThread` carry an extra authorization rule: a sign-out
prompt in `message.dispatch`, `queued-run.edit`, `delegated_task.request` or
`launchThread.initialMessage` also requires `providers:manage`
(`auth/RpcAuthorization.ts` line 303, `orchestration-v2/CommandPolicy.ts`).

## 1. Core data shapes

All engine files live under `server/src/services/orch_engine/`, declared from
`server/src/services/orch_engine.rs`. The engine is a family module like `vcs` or
`settings`: it registers with one line in `server/src/services/mod.rs::route` and
never edits `services/orchestration.rs` (ORCHSTORE's file). See section 3 for why.

### 1.1 Commands, in `orch_engine/command.rs`

```rust
/// Decoded strictly from the client payload; unknown fields are an error.
pub enum Command {
    ThreadCreate(ThreadCreate),
    ThreadStop { command_id: CommandId, thread_id: ThreadId,
                 reason: Option<String>, stop_delegated_tasks: Option<bool> },
    ThreadArchive { command_id: CommandId, thread_id: ThreadId },
    // ... 59 variants, one per `Schema.Literal` in OrchestrationV2Command
    MessageDispatch(MessageDispatch),
    RunInterrupt(RunInterrupt),
    CheckpointRollback(CheckpointRollback),
    ThreadFork(ThreadFork),
    ProviderSwitch(ProviderSwitch),
}

/// Only the engine builds these; no client payload decodes to one.
pub enum InternalCommand {
    RunOutputSubmit { .. },
    ThreadGuestShareOpen { .. },
    ThreadWorkspaceMove { .. },
    DelegatedTaskRemoteRequest { .. },
    CheckpointRollbackFail { .. },
    // ... 21 variants
}

pub enum ServerCommand { Client(Command), Internal(InternalCommand) }

impl ServerCommand {
    pub fn command_id(&self) -> CommandId;
    /// `thread.fork`/`thread.merge_back` use `targetThreadId`; the four
    /// `delegated_task.*` commands and `thread.created.record` use
    /// `parentThreadId`. Everything else uses `threadId`.
    /// Mirrors `Orchestrator.ts::commandThreadId` (line 683).
    pub fn thread_id(&self) -> ThreadId;
    pub fn type_tag(&self) -> &'static str;
}
```

Large variants get their own struct so no enum arm is wider than a few fields.
`ThreadCreate` alone has 20 fields including `initialMessage`, `importedNativeThread`,
`linkOrigin`, `delegatedFrom` and `workflowRun`.

### 1.2 Events, in `orch_engine/event.rs`

```rust
pub struct EventBase {
    pub id: EventId,
    pub thread_id: ThreadId,
    pub run_id: Option<RunId>,
    pub node_id: Option<NodeId>,
    pub driver: Option<ProviderDriverKind>,
    pub provider_instance_id: Option<ProviderInstanceId>,
    pub raw_event_id: Option<RawEventId>,
    pub occurred_at: Timestamp,          // DateTimeUtc on the wire
}

pub enum DomainEvent {
    /// `thread.created` and the 24 `thread.*` literals that share AppThread.
    Thread { base: EventBase, kind: ThreadEventKind, payload: AppThread },
    RunCreated { base: EventBase, payload: Run },
    RunUpdated { base: EventBase, payload: Run },
    RunAttemptCreated { base: EventBase, payload: RunAttempt },
    NodeUpdated { base: EventBase, payload: ExecutionNode },
    SubagentUpdated { base: EventBase, payload: Subagent },
    ProviderSessionUpdated { base: EventBase, payload: ProviderSession },
    ProviderThreadUpdated { base: EventBase, payload: ProviderThread },
    ProviderTurnUpdated { base: EventBase, payload: ProviderTurn },
    RuntimeRequestUpdated { base: EventBase, payload: RuntimeRequest },
    MessageUpdated { base: EventBase, payload: ConversationMessage },
    TurnItemUpdated { base: EventBase, payload: TurnItem },
    PlanUpdated { base: EventBase, payload: PlanArtifact },
    CheckpointCaptured { base: EventBase, payload: Checkpoint },
    // ... 50 type strings in all
}

pub struct StoredEvent {
    pub sequence: u64,
    pub command_id: Option<CommandId>,
    pub event: DomainEvent,
}
```

`ThreadEventKind` is a plain enum over the 25 thread literals, so one payload shape
serves them all, exactly as the original union does.

### 1.3 The decider output, in `orch_engine/plan.rs`

This is the shape the whole write path turns on. It is `dispatchOnce`'s return type in
`Orchestrator.ts` line 16791.

```rust
#[derive(Default)]
pub struct Plan {
    pub events: Vec<DomainEvent>,
    pub effects: Vec<PendingEffect>,
    pub cancel_unsettled: Option<CancelUnsettled>,
    pub update_delegated_completion_only_run_id: Option<RunId>,
}

pub struct CancelUnsettled {
    pub effect_types: Vec<EffectKind>,
    pub reason: String,
}

pub struct PendingEffect {
    pub id: String,                      // uuid v4
    pub command_id: CommandId,
    pub thread_id: ThreadId,
    pub request: EffectRequest,
    pub available_at: Option<Timestamp>,
}

/// Why a command was refused before anything committed. Each variant maps to one
/// original tagged error from `OrchestratorV2Error` (Orchestrator.ts line 416).
pub enum Rejection {
    ThreadAlreadyExists { .. },
    CommandRejected { .. },
    SubagentThreadReadOnly { .. },
    ThreadMoved { .. },
    ThreadAboveModeLimit { .. },
    ProviderSelectionBusy { .. },
    RuntimeModeAboveCeiling { .. },
    CommandPreviouslyRejected { .. },
    CommandIdConflict { .. },
    ProviderInstanceDisabled { .. },
    WorktreeRestore { .. },
    Unsupported { detail: String },      // recorded refusal, this port only
}
```

### 1.4 Deciders, in `orch_engine/decider.rs`

Pure functions. No I/O, no clock, no randomness: the caller passes `now` and a
pre-seeded `IdAllocator`. This is what makes the 10 slices parallel and testable.

```rust
pub struct DecideInput<'a> {
    pub state: &'a ThreadState,
    pub command: &'a ServerCommand,
    pub now: Timestamp,
    pub ids: &'a mut IdAllocator,
    pub policy: &'a RuntimePolicy,       // mode ceiling, dispatch-mode limit, scopes
}

pub type Decided = Result<Plan, Rejection>;

/// One of these per slice, all with the same signature, so `dispatch` is a flat match
/// and no two slices share a function body.
pub trait Decider {
    fn decide(&self, input: DecideInput<'_>) -> Decided;
}
```

Each Wave-B slice owns one `decide_*.rs` with free functions, and registers nothing:
`orch_engine/dispatch.rs` (written once in Wave A) holds the single `match
command.type_tag()` that calls them.

### 1.5 Aggregate, in `orch_engine/state.rs`

```rust
/// The thread aggregate: the decider's whole view of the world. Field for field
/// `OrchestrationV2ThreadProjection` (orchestrationV2.ts line 2461).
#[derive(Default)]
pub struct ThreadState {
    pub thread: Option<AppThread>,
    pub runs: Vec<Run>,
    pub attempts: Vec<RunAttempt>,
    pub nodes: Vec<ExecutionNode>,
    pub subagents: Vec<Subagent>,
    pub provider_sessions: Vec<ProviderSession>,
    pub provider_threads: Vec<ProviderThread>,
    pub provider_turns: Vec<ProviderTurn>,
    pub runtime_requests: Vec<RuntimeRequest>,
    pub messages: Vec<ConversationMessage>,
    pub plans: Vec<PlanArtifact>,
    pub turn_items: Vec<TurnItem>,
    pub checkpoint_scopes: Vec<CheckpointScope>,
    pub checkpoints: Vec<Checkpoint>,
    pub context_handoffs: Vec<ContextHandoff>,
    pub context_transfers: Vec<ContextTransfer>,
    pub updated_at: Timestamp,
}

/// A narrowed load, so a decider that needs only the thread row does not read a
/// thousand turn items. Mirrors `ProjectionRecordFilter` (ProjectionStore.ts line 395).
#[derive(Default)]
pub struct StateFilter {
    pub run_ids: Option<Vec<RunId>>,
    pub run_statuses: Option<Vec<RunStatus>>,
    pub include_latest_run: bool,
    pub turn_item_run_ids: Option<Vec<Option<RunId>>>,
    pub message_ids: Option<Vec<MessageId>>,
    pub recent_message_limit: Option<usize>,
    pub runtime_request_statuses: Option<Vec<RuntimeRequestStatus>>,
    pub row_limit: Option<usize>,
    // ... the filters a decider actually uses; add one only with its caller
}
```

### 1.6 Projector, in `orch_engine/projector.rs`

```rust
/// The fold. One event at a time, no allocation of the whole history.
/// Upsert by id for every record kind; `thread.deleted` clears the aggregate.
pub fn apply(state: &mut ThreadState, event: &DomainEvent);

/// Replay used by tests and by recovery.
pub fn fold(events: impl IntoIterator<Item = StoredEvent>) -> ThreadState;
```

### 1.7 Reactors, in `orch_engine/reactor.rs`

A reactor turns a committed event into a follow-up `InternalCommand`. The original runs
these as Effect fibers (`PullRequestSyncReactor.ts`, `PullRequestWatchReactor.ts`,
`DelegatedTaskQuestionReactor.ts`, `UsageLimitRecoveryWorker.ts`,
`IdleCompactionService.ts`, `ProjectionMaintenance.ts`).

```rust
pub trait Reactor: Send + Sync {
    fn name(&self) -> &'static str;
    /// Reads the committed event, never the live projection, so it cannot race the
    /// writer. Returns commands to dispatch, which go through the same decider path.
    fn react(&self, stored: &StoredEvent, state: &ThreadState) -> Vec<InternalCommand>;
}
```

### 1.8 Effect outbox, in `orch_engine/effect.rs` and `orch_engine/outbox.rs`

```rust
pub enum EffectRequest {
    ProviderRuntimeContinue { source_run_id: RunId, process_loss_count: Option<u32>,
                              cause: Option<ProviderExit> },
    ProviderSessionDetach { .. },
    ProviderSessionApplyModelSelection { .. },
    ProviderSessionApplyThreadTitle { title: String },
    ProviderTurnStart { run_id: RunId },
    ProviderTurnInterrupt { .. },
    ProviderTurnSteer { .. },
    ProviderTurnRestart { .. },
    RuntimeRequestRespond { .. },
    ProviderThreadRollback { .. },
    CheckpointCapture { run_id: RunId, scope_id: CheckpointScopeId },
    ScheduledTasksCleanup,
    TerminalCleanup,
    PreviewCleanup,
    AttachmentCleanup { attachment_ids: Vec<String>, skip_referenced: Option<bool> },
    ThreadContentPurge,
    ThreadTitleGenerate { kind: TitleGenerateKind },
    DelegatedTasksStop { reason: Option<String> },
}

pub enum EffectStatus { Pending, Running, Succeeded, Failed, Cancelled }

/// `REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS` (11) are re-enqueued after a restart;
/// `PROCESS_BOUND_EFFECT_TYPES` (7) are cancelled. EffectOutbox.ts lines 149-172.
pub fn replay_safe(kind: EffectKind) -> bool;
```

`outbox.rs` holds the sqlite table and the lease protocol, one method per
`EffectOutboxV2Shape` member (`EffectOutbox.ts` line 222): `enqueue`, `claim_next`,
`succeed`, `retry`, `fail`, `cancel_unsettled`, `signal_cancellations`,
`await_settled`, `reconcile_after_process_loss`, `prune_settled`, `first_steer`,
`has_unsettled_checkpoint_capture`, `list_by_command_id`, `next_claimable_at`.

### 1.9 Write path, in `orch_engine/commit.rs`

```rust
pub struct DispatchResult {
    pub sequence: u64,
    pub stored_events: Vec<StoredEvent>,
    pub replayed: bool,
}

/// One transaction: insert the command receipt, append the events, apply them to the
/// projection tables, enqueue the plan's effects, cancel what the plan cancels.
/// A duplicate commandId returns the earlier receipt instead of committing again
/// (Orchestrator.ts line 17562). Idempotent by construction.
pub async fn commit_command(
    store: &dyn Store,
    command: &ServerCommand,
    plan: Plan,
) -> Result<DispatchResult, CommitError>;
```

Concurrency: one writer task per thread id, serialized by a `HashMap<ThreadId,
Arc<Mutex<()>>>` keyed lock plus a single sqlite write connection. Cascading stops
(`Orchestrator.ts` line 17766) take ancestor locks before descendants, in the original's
order, so the lock order cannot deadlock.

### 1.10 Store seam, in `orch_engine/store.rs`

The engine declares what it needs; ORCHSTORE's module satisfies it. One bridge file,
owned by the engine, keeps either side free to change internals.

```rust
pub trait Store: Send + Sync {
    fn load_state(&self, thread: ThreadId, filter: &StateFilter) -> BoxFut<'_, Result<ThreadState, StoreError>>;
    fn latest_sequence(&self, thread: Option<ThreadId>) -> BoxFut<'_, Result<u64, StoreError>>;
    fn read_events(&self, q: EventQuery) -> BoxFut<'_, Result<Vec<StoredEvent>, StoreError>>;
    fn receipt(&self, id: CommandId) -> BoxFut<'_, Result<Option<CommandReceipt>, StoreError>>;
    /// The one transactional write. Returns the receipt and the stored events.
    fn commit(&self, input: CommitInput<'_>) -> BoxFut<'_, Result<Committed, StoreError>>;
    fn subscribe_committed(&self) -> broadcast::Receiver<Arc<StoredEvent>>;
}

pub type BoxFut<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;
```

`BoxFut` over `async_trait` keeps `Cargo.toml` unchanged. `dyn` traits are not
async-fn-compatible on rustc 1.97.

## 2. The seam with Dot's provider runtime

Dot owns RUST-ACP-01: the ACP runtime and the `provider.*` RPCs. Today that is
`server/src/acp_transport.rs` (106 KB), `acp_instance_store.rs` (61 KB),
`acp_text_session.rs`, `acp_catalog.rs`, `acp_launch_contract.rs`,
`acp_option_update.rs`, `acp_process.rs`, `acp_registry_settings.rs`,
`acp_instance_draft.rs`, `fixture_acp_peer.rs`, `provider_probe.rs`. None of it is an
event-streaming adapter: `AcpTransport::prompt_text` is a single request/response call.

The engine must never name an ACP type, and Dot must never edit an engine file. One
trait file does that.

### 2.1 Engine owns the contract, in `orch_engine/provider.rs`

Ported from `packages/provider-core/src/server/ProviderAdapter.ts` (927 lines) and
`orchestration-v2/ProviderAdapterRegistry.ts`.

```rust
pub trait ProviderAdapter: Send + Sync {
    fn instance_id(&self) -> &ProviderInstanceId;
    fn driver(&self) -> ProviderDriverKind;
    /// Set when the runtime rates its version at the handshake; the host then skips
    /// its own compatibility check.
    fn checks_version_at_handshake(&self) -> bool { false }
    fn capabilities(&self) -> BoxFut<'_, Result<ProviderCapabilities, AdapterError>>;
    fn plan_selection_transition(&self, input: SelectionTransitionInput)
        -> BoxFut<'_, Result<SelectionTransitionPlan, AdapterError>>;
    fn open_session(&self, input: OpenSessionInput)
        -> BoxFut<'_, Result<Arc<dyn ProviderSession>, AdapterError>>;
}

pub trait ProviderSession: Send + Sync {
    fn provider_session(&self) -> &ProviderSessionRecord;
    /// Every adapter event for this session. Multi-consumer; the engine fans out.
    fn subscribe(&self) -> broadcast::Receiver<AdapterEvent>;
    fn can_resume_after_restart(&self) -> bool { true }
    fn background_tasks_end_with_process(&self) -> bool { false }

    fn ensure_thread(&self, i: EnsureThreadInput) -> BoxFut<'_, Result<ProviderThread, AdapterError>>;
    fn resume_thread(&self, i: ResumeThreadInput) -> BoxFut<'_, Result<ProviderThread, AdapterError>>;
    fn start_turn(&self, i: TurnInput) -> BoxFut<'_, Result<(), AdapterError>>;
    fn steer_turn(&self, i: SteerInput) -> BoxFut<'_, Result<(), AdapterError>>;
    fn interrupt_turn(&self, i: InterruptInput) -> BoxFut<'_, Result<(), AdapterError>>;
    fn respond_to_runtime_request(&self, i: RuntimeRequestResponseInput)
        -> BoxFut<'_, Result<(), AdapterError>>;
    fn read_thread_snapshot(&self, i: ReadSnapshotInput)
        -> BoxFut<'_, Result<ThreadSnapshot, AdapterError>>;
    fn rollback_thread(&self, i: RollbackInput) -> BoxFut<'_, Result<ThreadSnapshot, AdapterError>>;
    fn fork_thread(&self, i: ForkInput) -> BoxFut<'_, Result<ProviderThread, AdapterError>>;

    // Optional in the original; `None` here means the capability is not advertised.
    fn apply_model_selection(&self, _i: ApplyModelSelectionInput)
        -> Option<BoxFut<'_, Result<(), AdapterError>>> { None }
    fn apply_thread_title(&self, _i: ApplyTitleInput)
        -> Option<BoxFut<'_, Result<(), AdapterError>>> { None }
    fn resume_turn(&self, _i: ResumeTurnInput) -> Option<BoxFut<'_, Result<(), AdapterError>>> { None }
    fn compact_thread(&self, _i: TurnInput) -> Option<BoxFut<'_, Result<(), AdapterError>>> { None }
    fn stop_subagent(&self, _i: StopSubagentInput)
        -> Option<BoxFut<'_, Result<Option<SubagentOutcome>, AdapterError>>> { None }
    fn unload_thread(&self, _i: UnloadInput) -> Option<BoxFut<'_, Result<(), AdapterError>>> { None }
    fn inject_history(&self, _i: HistoryInput) -> Option<BoxFut<'_, Result<bool, AdapterError>>> { None }
}

/// 16 variants, one per `ProviderAdapterV2Event` member.
pub enum AdapterEvent {
    AppThreadCreated { driver: ProviderDriverKind, app_thread: AppThread, create_only: bool },
    ProviderSessionUpdated { .. },
    ProviderThreadUpdated { pending_background_work: Option<bool>, session_scoped: Option<bool>,
                            retained_native_turn_ids: Option<Vec<String>>, .. },
    ThreadModelSelectionUpdated { changes: Vec<SelectionChange>, .. },
    ProviderTurnUpdated { .. },
    NodeUpdated { .. },
    SubagentUpdated { .. },
    MessageUpdated { .. },
    TurnItemUpdated { .. },
    SteerUpdated { .. },
    BackgroundWorkUpdated { .. },
    BackgroundWorkLost { .. },
    CommandOutputDelta { .. },
    PromptSuggestionUpdated { .. },
    RuntimeRequestUpdated { .. },
    PlanUpdated { .. },
    TurnTerminal { status: TurnTerminalStatus, failure: Option<ProviderFailure>,
                   thread_disposition: ThreadDisposition, prompt_dropped: bool,
                   child_turns_continue: bool, retained_runtime_request_ids: Vec<RuntimeRequestId>,
                   .. },
}
```

### 2.2 Registry, in `orch_engine/provider_registry.rs`

```rust
pub struct ProviderRegistry { /* RwLock<HashMap<ProviderInstanceId, Arc<dyn ProviderAdapter>>> */ }

impl ProviderRegistry {
    pub fn get(&self, id: &ProviderInstanceId) -> Result<Arc<dyn ProviderAdapter>, LookupError>;
    pub fn list(&self) -> Vec<ProviderInstanceId>;
    pub fn metadata(&self, id: &ProviderInstanceId) -> Option<AdapterMetadata>;
    /// Dot's code calls this once at startup, and again when provider settings change.
    pub fn register(&self, adapter: Arc<dyn ProviderAdapter>);
    pub fn retire(&self, id: &ProviderInstanceId);
}
```

### 2.3 Who edits what

| File | Owner |
| --- | --- |
| `orch_engine/provider.rs`, `provider_registry.rs` | the engine wave (ORCH-CORE) |
| `orch_engine/fake.rs` (test-only adapter) | the engine wave (ORCH-CORE) |
| `server/src/acp_provider_adapter.rs` (new, `impl ProviderAdapter for AcpAdapter`) | Dot |
| every existing `server/src/acp_*.rs`, `provider_probe.rs` | Dot |
| `server/src/services/provider.rs` (the 18 `provider.*` tags) | Dot |
| `server/src/main.rs` registry construction (one call) | Dot |

Both sides proceed from the trait file alone. Until Dot lands an adapter the registry is
empty, every provider-bound command refuses with the original
`ProviderAdapterRegistryLookupError` shape, and the engine's own tests use `fake.rs`.
The trait file changes only by agreement, recorded in `tasks/RUST-ORCH-PLAN.md` and
`TASKS.md`.

## 3. Sequenced slices

ORCHSTORE is building `server/src/services/orchestration.rs` plus
`services/orchestration/**`: the sqlite event store, the command receipt table, the
projection tables and the 14 read methods (`getThreadProjection`, `getTurnItem`,
`getTurnDiff`, `getFullThreadDiff`, `searchThreads`, `searchThread`, `getThreadFamily`,
`getThreadTitles`, `getThreadLinkMetadata`, `getWorktreeThreadIds`,
`getOlderSettledThreads`, `getArchivedShellSnapshot`, `getWorkflowScript`,
`getNativeChildWork`).

The engine therefore lives in its own family, `services/orch_engine.rs` plus
`services/orch_engine/**`, and consumes ORCHSTORE through the `Store` trait in 1.10.
That keeps ORCHSTORE's glob clean and costs one line in `services/mod.rs::route`, the
same line every other family gets.

### Stage A, one worker, blocking

**ORCH-CORE.** Everything in section 1 and 2 as types, plus the dispatch scaffold, plus
a stub file for every Stage-B slice so that no Stage-B worker ever edits a shared file.

- Owns: `server/src/services/orch_engine.rs`; `orch_engine/{ids,command,event,plan,
  decider,state,projector,reactor,effect,outbox,commit,store,provider,provider_registry,
  fake,errors,dispatch}.rs`; the stub `orch_engine/{decide_thread,decide_message,
  decide_run,launch,session,turn_start,turn_control,ingest,subscribe_thread,
  subscribe_shell,command_output,prompt_suggestion,search_stream,checkpoint,workflow,
  handoff,context_transfer,delegate,fork,guest}.rs`, each `pub fn decide(..) ->
  Option<Decided> { None }` or the slice's equivalent; one `pub mod` line and one
  `orch_engine::dispatch` line in `server/src/services/mod.rs`;
  `server/tests/orch_core.rs`; `server/fixtures/orch-core-*.json`;
  `tools/verify-orch-core.mjs`; `tasks/RUST-SWARM-ORCH-CORE.md`.
- Read: `packages/contracts/src/orchestrationV2.ts` (whole file),
  `orchestration-v2/{EffectOutbox,EventStore,EventSink}.ts`,
  `orchestration-v2/Orchestrator.ts` lines 240-620 and 16791-17800,
  `packages/provider-core/src/server/ProviderAdapter.ts`,
  `orchestration-v2/ProviderAdapterRegistry.ts`,
  `persistence/Migrations/055_OrchestrationV2.ts`.
- Tests: strict decode of one pinned payload per command variant (80), per event type
  (50), per effect request (18); refusal of an unknown field and of an unknown variant;
  `projector::fold` over a hand-written 30-event history; `commit_command` twice with
  one `commandId` returns `replayed: true` and appends nothing.
- Check: `node --experimental-strip-types tools/verify-orch-core.mjs` decodes every
  fixture reply with `WsRpcGroup.requests.get(tag)` and `onExcessProperty: "error"`;
  `cargo test -p t3-native-server --test orch_core`.
- Gate for Stage B: the commit SHA of ORCH-CORE. Stage-B workers branch from it.

### Stage B, nine workers, parallel

Every slice: own files only, own test file, own fixture file, own verify script, own
`tasks/RUST-SWARM-<ID>.md`. No slice edits `orch_engine/dispatch.rs`,
`services/mod.rs`, `main.rs`, `auth/`, `Cargo.toml`, or another slice's file.

That rule holds because Stage A removes the need for it, not because this document
states it. Telling nine workers to be careful with one `dispatch.rs` is an
instruction, and instructions are not concurrency control. Stage A writes every
Stage-B file as a compiling stub and every registration line in advance, so a
Stage-B worker that followed no rule at all would still find nothing shared to
write. The engine also takes no new crate: the `Store` and `ProviderAdapter` traits
use the local `BoxFut` alias instead of `async_trait`, so `Cargo.toml` stays
untouched and nine workers cannot collide in it.

**ORCH-THREAD.** The 20 thread-lifecycle commands: `thread.archive`, `.unarchive`,
`.delete`, `.settle`, `.auto-settle`, `.auto-settle.set`, `.unsettle`, `.snooze`,
`.unsnooze`, `.pin`, `.unpin`, `.pin.reorder`, `.active.reorder`, `.tag.set`,
`.tool-overrides.set`, `.visit`, `.mark-unread`, `.metadata.update`,
`.runtime-mode.set`, `.interaction-mode.set`, `.model-selection.set`.
- Owns `orch_engine/decide_thread.rs`, `tests/orch_thread.rs`,
  `fixtures/orch-thread-*.json`, `tools/verify-orch-thread.mjs`.
- Read `Orchestrator.ts` `dispatchThreadVisit`, `dispatchThreadArchive` and the
  `thread.*` arms of `dispatchOnce`; `ThreadSettlementService.ts`; `RuntimePolicy.ts`;
  `DispatchModeLimit.ts`.
- Proves it: each command produces exactly the original's event list (type, order,
  payload) for a seeded `ThreadState`; a runtime mode above the policy ceiling refuses
  with `OrchestratorRuntimeModeAboveCeilingError`; settle on a thread with a live run
  refuses.

**ORCH-MESSAGE.** `thread.create`, `message.dispatch`, `orchestration.launchThread`,
`prepared-run.{release,progress,fail,retry}`, `queued-run.{start,reorder,cancel,edit}`,
`queue.resume`, `queued-message.promote-to-steer`, `notification.delivery.accept`,
`thread.user-input.dismiss`, `runtime-request.respond`.
- Owns `orch_engine/decide_message.rs`, `orch_engine/launch.rs`,
  `tests/orch_message.rs`, `fixtures/orch-message-*.json`,
  `tools/verify-orch-message.mjs`.
- Read `ThreadMessageIntake.ts`, `ThreadLaunchService.ts`, `QueuedRunOrder.ts`,
  `RunExecutionService.ts`, `AttachmentClaims.ts`, `CommandPolicy.ts`,
  `RuntimeRequestService.ts`; `orchestrationV2.ts` `OrchestrationV2ThreadLaunchInput`
  (line 4364) and `...LaunchResult` (4387).
- Proves it: `launchThread` returns `{threadId, projection, resumed, sequence}` that
  decodes with the original schema; `thread.create` with `initialMessage` commits the
  thread and its first run in one sequence; a sign-out prompt without `providers:manage`
  returns `missing_scope("providers:manage")`; a queued edit that omits `attachments`
  keeps the queued ones.

**ORCH-RUN.** `thread.stop`, `run.interrupt`, `subagent.stop`,
`orchestration.forceStopThread`, `run.output.submit`, `thread.interrupt.unresponsive`,
`thread.background-work.settle`, `prepared-run` failure paths.
- Owns `orch_engine/decide_run.rs`, `orch_engine/stop.rs`, `tests/orch_run.rs`,
  `fixtures/orch-run-*.json`, `tools/verify-orch-run.mjs`.
- Read `Orchestrator.ts` `interruptRunFollowingRestart`, `cancelDelegatedTask`,
  `ThreadStop.test.ts`, `RunFinalizationService.ts`, `RunFinalizationQueue.test.ts`,
  `runInterruptResult.ts`, `RestartContinuation.ts`, `RestartBackgroundNote.ts`,
  `ThreadManagementService.ts` `forceStopThread`.
- Proves it: Stop on a running turn emits the interrupt request item, enqueues
  `provider-turn.interrupt` and settles the run on the terminal; `stopDelegatedTasks:
  false` leaves children alone; `forceStopThread` settles without waiting for the
  provider; a second Stop for the same `commandId` replays.

**ORCH-OUTBOX.** The outbox table, the worker loop, lease and retry, cancellation
signalling, restart reconciliation, pruning. Dispatches the 11 non-provider effect
kinds; the 7 process-bound ones call into ORCH-TURN's services through
`orch_engine/session.rs`'s public API only.
- Owns `orch_engine/outbox_sqlite.rs`, `orch_engine/worker.rs`,
  `tests/orch_outbox.rs`, `fixtures/orch-outbox-*.json`.
- Read `EffectOutbox.ts` (845), `EffectWorker.ts` (1176), `ResourceCleanupService.ts`,
  `persistence/Migrations/OrchestrationV2/EffectCancellation.ts`.
- Proves it: `claim_next` under two workers hands the row to exactly one; a failing
  effect retries with the original backoff then fails; `reconcile_after_process_loss`
  re-enqueues the 11 replay-safe kinds and cancels the 7 process-bound ones;
  `cancel_unsettled` wakes `await_settled`; `prune_settled` keeps failed rows.

**ORCH-TURN.** The provider session manager, turn start, turn control, and the ingestor
that turns `AdapterEvent` into `DomainEvent`. The end-to-end turn gate lives here.
- Owns `orch_engine/session.rs`, `turn_start.rs`, `turn_control.rs`, `ingest.rs`,
  `tests/orch_turn.rs`, `tests/orch_e2e_turn.rs`, `fixtures/orch-turn-*.json`,
  `tools/verify-orch-turn.mjs`.
- Read `ProviderSessionManager.ts` (4017), `ProviderTurnStartService.ts` (2940),
  `ProviderTurnControlService.ts`, `ProviderEventIngestor.ts`,
  `ProviderSessionTransitionPolicy.ts`, `ProviderRuntimeRecoveryService.ts`,
  `ProviderCommitBatch.ts`, `assistantStreaming.ts`,
  `Adapters/ProviderTextDeltaCoalescer.ts`, `testkit/{DeterministicRuntime,
  ProviderReplayHarness,OrchestratorScenario}.ts`.
- Proves it, and this is the wave's headline check: `tests/orch_e2e_turn.rs` registers
  `fake::FakeAdapter` (from ORCH-CORE) in the registry, dispatches `thread.create` with
  an `initialMessage`, lets the outbox worker run, feeds the fake adapter's scripted
  `AdapterEvent` stream (text delta, tool call, `runtime_request.updated` approval, the
  approval response, `turn.terminal { status: completed }`), and asserts: the committed
  event sequence matches a pinned list; `subscribeThread` replays it in order; the run
  ends `settled`; the projection decodes with `OrchestrationV2ThreadProjection`. No
  network, no real binary, no credentials. The fake adapter is a scripted
  `Vec<AdapterEvent>` plus a record of the calls the engine made.

**ORCH-SUBS.** `orchestration.subscribeThread`, `subscribeShell`,
`subscribeCommandOutput`, `subscribePromptSuggestion`, `searchThreadStream`.
- Owns `orch_engine/subscribe_thread.rs`, `subscribe_shell.rs`, `command_output.rs`,
  `prompt_suggestion.rs`, `search_stream.rs`, `tests/orch_subs.rs`,
  `fixtures/orch-subs-*.json`, `tools/verify-orch-subs.mjs`.
- Read `ThreadStream.ts` (`decideThreadResume`, `buildBoundedThreadStreamSnapshot`,
  the three replay bounds), `ShellStream.ts`, `CommandOutputHub.ts`,
  `Adapters/promptSuggestion.ts`, `ThreadLiveEventCoalescer.ts`, `LiveStreamBudget.ts`,
  `ThreadViewers.ts`, `threadSnapshotBody.ts`, `boundedSnapshotTransport.test.ts`,
  `ThreadSearch.ts`; `orchestrationV2.ts` `OrchestrationV2ThreadStreamItem` (4643),
  `...ShellStreamItem` (2712), `...CommandOutputFrame` (4328),
  `...PromptSuggestion` (4351).
- Proves it: a fresh `subscribeThread` sends `snapshot` then live `event` items, and
  sends `synchronized` after the replayed part only when the input asks for it with
  `requestCompletionMarker: true` (`ws.ts` line 946); with `afterSequence` inside the
  replay bounds it sends only `event` items from that sequence; past
  `THREAD_RESUME_MAX_REPLAY_EVENTS` (128) or
  `..._ENCODED_BYTES` (1 MiB) it sends a `snapshot` instead; an unknown event type
  arrives as `unknown-event` and still advances the cursor; `subscribeShell` with no
  replayable cursor and `httpSnapshotFallback` sends `snapshot-required`;
  `subscribeCommandOutput` sends `replace` then `append` then `running: false`.

**ORCH-CHECKPOINT.** `checkpoint.rollback`, `checkpoint.rollback.fail`, scope creation,
capture, rollback safety, and the `checkpoint.capture` effect handler.
- Owns `orch_engine/checkpoint.rs`, `orch_engine/checkpoint_store.rs`,
  `tests/orch_checkpoint.rs`, `fixtures/orch-checkpoint-*.json`,
  `tools/verify-orch-checkpoint.mjs`.
- Read `CheckpointService.ts` (1249), `CheckpointCaptureService.ts`,
  `CheckpointRollbackService.ts`, `CheckpointRestoreSafety.ts`,
  `CheckpointScopeOwnership.test.ts`, `apps/server/src/checkpointing/**` (838).
- Proves it: capture on a disposable git repo created by the test records the scope
  baseline and the file totals; rollback with a dirty working tree refuses with the
  original error and changes no file; a rollback whose scope is owned by another thread
  refuses; `restoreFiles: false` rolls back the provider thread and leaves files alone.

**ORCH-WORKFLOW.** `workflows.answer`, `.resume`, `.cancel`,
`orchestration.stopWorkflow`, the workflow run store, and the agent-step thread link
(`thread.create` with `workflowRun`).
- Owns `orch_engine/workflow.rs`, `orch_engine/workflow_store.rs`,
  `tests/orch_workflow.rs`, `fixtures/orch-workflow-*.json`,
  `tools/verify-orch-workflow.mjs`.
  It does **not** touch `services/scheduled.rs`. That family answers the other seven
  `workflows.*` tags with its engine-off refusal and its `dispatch` returns `None` for
  any tag outside its `METHODS` table (`services/scheduled.rs` line 148), so
  `answer`, `resume` and `cancel` are free whatever order `route` tries the families in.
- Read `workflows/{WorkflowStore,WorkflowEngine,WorkflowRuntime,workflowAgent,
  WorkflowAgentThreads,Workflows}.ts`, `packages/contracts/src/workflow.ts`,
  `orchestration-v2/{workflowAgentAnswers,workflowAgentTranscript,workflowScriptQuery}.ts`,
  `ThreadManagementService.ts` `stopWorkflow`,
  `persistence/Migrations/110_Workflows.ts` and 113-125.
- Proves it: a seeded waiting run answered through `workflows.answer` moves to
  `running` and its `WorkflowRun` decodes with the original schema; `resume` on a
  paused run clears `resumesAt`; `cancel` ends it with the given reason;
  `stopWorkflow` on a thread that is a workflow agent step stops the thread and the
  run; a run id that does not exist returns `WorkflowRequestError`.
- Scope note: this slice ports the run store and the three control methods. The step
  DSL, hooks, pools and the forge stay a recorded refusal this wave (section 4).

**ORCH-HANDOFF.** `threadHandoff.options/start/cancel/adopt`, `thread.handoff.update`,
`provider.switch`, `provider-session.detach`, context handoff and transfer.
- Owns `orch_engine/handoff.rs`, `orch_engine/context_transfer.rs`,
  `tests/orch_handoff.rs`, `fixtures/orch-handoff-*.json`,
  `tools/verify-orch-handoff.mjs`.
- Read `ContextHandoffService.ts`, `ContextHandoffDelivery.ts`,
  `ContextHandoffBudget.test.ts`, `ProviderSwitchService.ts`,
  `ProviderSessionTransitionPolicy.ts`, `modelSwitch.ts`, `ws.ts` lines 2833-2850;
  `orchestrationV2.ts` `OrchestrationV2ThreadHandoff` (184),
  `...ContextTransfer` (318), `...ContextHandoff` (1389).
- Proves it: `options` on a thread with no linked environment returns an empty list;
  `start` writes the `pending` handoff and the thread event; `adopt` moves it to
  `departed` with the new `threadId`; `cancel` clears it; `provider.switch` on a thread
  with a live run refuses with `OrchestratorProviderSelectionBusyError`;
  `provider-session.detach` enqueues the detach effect once.

**ORCH-DELEGATE.** `delegated_task.request`, `.wake-policy`,
`.completion-delivery.acknowledge`, `.dispose`, `.remote.{request,complete,stop}`,
`thread.fork`, `thread.merge_back`, `thread.created.record`, guest share
(`thread.guest-share.{open,close,redeem}`, `thread.guest-message.{submit,dismiss}`),
and the four `*_request.record` internal commands.
- Owns `orch_engine/delegate.rs`, `orch_engine/fork.rs`, `orch_engine/guest.rs`,
  `tests/orch_delegate.rs`, `fixtures/orch-delegate-*.json`,
  `tools/verify-orch-delegate.mjs`.
- Read `Orchestrator.ts` `recoverDelegatedTask`, `cancelDelegatedTask`,
  `planDelegatedCompletionDelivery`, `DelegatedTaskQuestionReactor.ts`,
  `delegatedTaskMessage.ts`, `RemoteDelegatedTask.test.ts`,
  `ThreadForkService.ts`, `ThreadImportService.ts`, `GuestShareDecider.ts`,
  `SecretRequestRecord.test.ts`, `NativeChildWorkQuery.ts`, `SubagentProjection.test.ts`.
- Proves it: a delegated request creates the child thread and the parent's subagent row
  in one commit; a completion delivery is acknowledged once and disposing it is
  idempotent; `thread.fork` from a turn copies the baseline and leaves the source
  untouched; a guest message from a closed share refuses.

### Dependency order inside Stage B

Only two edges matter and neither blocks a start:

- ORCH-OUTBOX's worker calls `orch_engine/session.rs` (ORCH-TURN). ORCH-CORE's stub
  gives both a compiling signature, so each builds against the stub and the real call
  lands when both are merged. ORCH-OUTBOX tests the 11 non-provider kinds; ORCH-TURN
  tests the 7 process-bound ones.
- ORCH-SUBS replays what ORCH-THREAD/MESSAGE/RUN commit. It seeds its own events
  directly through `Store::commit`, so it needs no decider.

## 4. Recorded refusals for this wave

State each one in the slice's log and return the original's typed error where there is
one, a clear `Failure` otherwise. None of these is parity; each is a named gap.

- Per-driver adapters. `ClaudeAdapterV2.ts` (16,533) and `CodexAdapterV2.ts` (10,209)
  are not in this wave. Only `fake.rs` and whatever Dot registers exist.
- The workflow step DSL, hooks, pools and the forge (`WorkflowEngine.ts`,
  `workflow.ts`, `WorkflowForge.ts`, about 3,300 lines).
- `textGeneration/**`: the `thread-title.generate` effect returns a deterministic
  placeholder from `placeholderThreadTitle.ts` rather than calling a model.
- `IdleCompaction`, `UsageLimitRecoveryWorker`, `ProjectionMaintenance` and the two
  pull-request reactors: the `Reactor` trait ships, the six reactors do not.
- `legacy/LegacyV1ThreadImporter.ts` (836) and `ThreadImportService.ts`.
- `mcpApps` and `mcpSignIn` on `ProviderSession` stay `None`.

## 5. Risks

1. **Fidelity at 115k lines.** `Orchestrator.ts` is 18,647 lines of decider for 80
   commands. Nine slices covering 80 commands in one wave will diverge from the
   original on edge paths that no fixture names. The mitigation that actually works is
   the pinned event list per command: each slice's test asserts the full event sequence
   for a seeded aggregate, so a divergence shows up as a diff, not as a silent pass.
   A fixture test is not a parity claim.
2. **Writer serialization.** The original holds per-thread Effect locks inside SQL
   transactions, with ancestors before descendants on a cascading stop. A Rust port
   with a single write connection plus keyed mutexes is correct but slower under
   fan-out. Measure before changing it.
3. **The store boundary moves.** The `Store` trait in 1.10 is written against
   ORCHSTORE's work in progress, which is not merged. If ORCHSTORE's public API differs,
   `orch_engine/store.rs` absorbs it; that is one file and one owner, by design.
4. **No real turn.** The e2e gate uses a fake adapter. Per `PORT-ROADMAP.md`, the real
   provider turn is the critical path and needs an authorized disposable account and an
   isolated host. Nothing in this wave closes that gate, and no slice may claim it.
5. **`subscribeThread` replay bounds are observable.** Clients restore omitted bodies
   from records they hold (`acceptDedupedBodies`, `acceptCompactIds`,
   `turnItemsOmitLocalVisible`). Getting a bound wrong makes a transcript silently
   incomplete rather than failing. ORCH-SUBS must test each opt-in flag separately.
6. **`thread.merge_back` and `delegated_task.*` are in the client union** but are
   server-shaped: they key off `targetThreadId` and `parentThreadId`. A wrong
   `thread_id()` puts events on the wrong aggregate and corrupts the projection. This
   is why `command_id`/`thread_id` live in ORCH-CORE, tested against all 80 variants,
   not in each slice.

## 6. Decisions needed

**For Manu**

1. Ownership carve-out: approve `services/orch_engine.rs` plus `services/orch_engine/**`
   as a new family, separate from ORCHSTORE's `services/orchestration/**`, and add a
   `RUST-ORCH-*` row per slice to `TASKS.md` with that boundary. Without this the engine
   and ORCHSTORE share a glob.
2. Does `orch_engine/projector.rs` own the event fold for both the engine and
   ORCHSTORE's projection tables, or does each keep its own? One fold is the
   recommendation; two will drift.
3. Where `ids.rs` lives. If ORCHSTORE ships id newtypes, ORCH-CORE re-exports them and
   defines none.
4. Stage A is one worker and blocks nine. Is that acceptable, or should ORCH-CORE land
   as a pre-wave commit on `rust-rewrite` first so all ten workers run in parallel?
5. Scope confirmation on section 4. In particular: a placeholder thread title is visible
   in the UI, so it is a parity gap a screenshot will catch.

**For Dot**

6. Sign off on the `ProviderAdapter`/`ProviderSession` trait in 2.1, or name the changes
   now. It is the one file both lanes depend on, and after Stage A it changes only by
   agreement.
7. Confirm Dot owns `server/src/acp_provider_adapter.rs` and the registry call in
   `main.rs`, and that no engine slice edits `acp_*.rs`, `provider_probe.rs` or
   `services/provider.rs`.
8. `AcpTransport::prompt_text` is request/response. The adapter contract needs a
   broadcast event stream per session. Does Dot wrap the existing transport in a task
   that fans frames out, or does the transport grow a subscription? The engine does not
   care which, but the answer sets who writes the coalescer for text deltas.
9. `canResumeAfterRestart`, `backgroundTasksEndWithProcess` and `nativeTurnKept` change
   how the engine settles a turn a restart cut off. Which does the ACP runtime support?

## 7. Done means, per slice

1. Every owned method decodes its payload strictly, implements the original behaviour or
   a recorded typed refusal, and has an integration test on observable replies.
2. One pinned fixture per family of replies decodes with the original Effect schemas
   (`node --experimental-strip-types tools/verify-orch-<slice>.mjs`, run from the
   worktree's `packages/contracts`, with `onExcessProperty: "error"`).
3. From `native/rust-rewrite`, with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`:
   `cargo fmt --all --check`,
   `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings`,
   `cargo test --locked -p t3-native-server`.
4. `tasks/RUST-SWARM-<ID>.md`: ID, base SHA, files, methods done of total, commands and
   results, gaps.
5. No real credentials and no network in any test. Git tests set
   `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1`.
