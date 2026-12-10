// Capture prepared-run, runtime-request and provider-session plans from the
// original orchestrator, so the Rust decider test in `tests/orch_prepared.rs`
// compares against what it really emits.
//
// The layer is the one `capture-orch-message.mjs` uses: an in-memory database,
// a Codex adapter that is never asked to run, no effect worker, a fixed clock
// and a runtime policy that names one workspace. Runtime requests and provider
// sessions only ever come from a live provider, so the capture applies them to
// the projection directly, as `Orchestrator.control-reads.test.ts` does. Each
// case records the projection, dispatches one command and writes the events it
// stored, the effects it queued, or the error it failed with. Run from the
// original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-prepared.mjs \
//     native/rust-rewrite/server/fixtures/orch-prepared-capture.json
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const src = (path) => import(pathToFileURL(`${server}/src/${path}`).href);
const require = createRequire(`${server}/package.json`);
const pkg = (name) => import(pathToFileURL(require.resolve(name)).href);
const contracts = await import(
  pathToFileURL(resolve(server, "../../packages/contracts/src/index.ts")).href
);

const Effect = await pkg("effect/Effect");
const Layer = await pkg("effect/Layer");
const Schema = await pkg("effect/Schema");
const Stream = await pkg("effect/Stream");
const Clock = await pkg("effect/Clock");
const DateTime = await pkg("effect/DateTime");
const SqlClient = await pkg("effect/sql/SqlClient");
const NodeCrypto = await pkg("@effect/platform-node/NodeCrypto");
const SqlitePersistence = await src("persistence/Sqlite.ts");
const ServerSettings = await src("serverSettings.ts");
const { CodexProviderCapabilitiesV2 } = await src("orchestration-v2/Adapters/CodexAdapterV2.ts");
const CommandReceiptStore = await src("orchestration-v2/CommandReceiptStore.ts");
const Orchestrator = await src("orchestration-v2/Orchestrator.ts");
const EffectOutbox = await src("orchestration-v2/EffectOutbox.ts");
const EventStore = await src("orchestration-v2/EventStore.ts");
const ProjectionStore = await src("orchestration-v2/ProjectionStore.ts");
const ProviderAdapterRegistry = await src("orchestration-v2/ProviderAdapterRegistry.ts");
const ThreadManagementService = await src("orchestration-v2/ThreadManagementService.ts");
const ProviderReplayHarness = await src("orchestration-v2/testkit/ProviderReplayHarness.ts");
const { userFacingDispatchErrorMessage } = await src("orchestration-v2/UserFacingErrors.ts");

const { OrchestrationV2DomainEvent, OrchestrationV2ThreadProjection } = contracts;
const encodeEvent = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2DomainEvent));
const encodeProjection = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadProjection));

const WORKSPACE = "/capture-workspace";
const instanceId = contracts.ProviderInstanceId.make("codex");
const driver = contracts.ProviderDriverKind.make("codex");
const adapter = {
  instanceId,
  driver,
  getCapabilities: () => Effect.succeed(CodexProviderCapabilitiesV2),
  planSelectionTransition: () => Effect.succeed({ type: "apply_on_next_turn" }),
  openSession: () => Effect.die("Runs here never reach a provider"),
};
const database = SqlitePersistence.layerMemory;
const layer = ThreadManagementService.layer.pipe(
  Layer.provideMerge(
    Layer.mergeAll(
      database,
      ProjectionStore.layer.pipe(Layer.provide(NodeCrypto.layerDigest), Layer.provide(database)),
      EventStore.layer.pipe(Layer.provide(database)),
      EffectOutbox.layer.pipe(Layer.provide(database)),
      ProviderReplayHarness.layerWithRegistry(
        { name: "capture-orch-prepared", runtimePolicyOverride: { cwd: WORKSPACE } },
        ProviderAdapterRegistry.layerFromAdapters([adapter]),
        { databaseLayer: database, runEffectWorker: false },
      ),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(CommandReceiptStore.layer.pipe(Layer.provide(database))),
);

const { CommandId, ThreadId, ProjectId, MessageId, EventId, NodeId, TurnItemId } = contracts;
const { RuntimeRequestId, ProviderSessionId } = contracts;

// Every dispatch reads this clock; each one moves it a second on.
let clockMillis = Date.parse("2026-12-01T10:00:00.000Z");
const fixedClock = {
  currentTimeMillisUnsafe: () => clockMillis,
  currentTimeMillis: Effect.sync(() => clockMillis),
  currentTimeNanosUnsafe: () => BigInt(clockMillis) * 1_000_000n,
  currentTimeNanos: Effect.sync(() => BigInt(clockMillis) * 1_000_000n),
  monotonicTimeNanosUnsafe: () => BigInt(clockMillis) * 1_000_000n,
  monotonicTimeNanos: Effect.sync(() => BigInt(clockMillis) * 1_000_000n),
  sleep: () => Effect.void,
};
const at = (effect) =>
  Effect.suspend(() => {
    clockMillis += 1_000;
    return Effect.provideService(effect, Clock.Clock, fixedClock);
  });
const dispatch = (command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    return yield* at(orchestrator.dispatch(command));
  });
const instant = () => DateTime.makeUnsafe(clockMillis);
let applied = 0;
const apply = (event) =>
  Effect.gen(function* () {
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    applied += 1;
    yield* projections.apply({
      id: EventId.make(`event:applied:${applied}`),
      occurredAt: instant(),
      ...event,
    });
  });

const create = (threadId) =>
  dispatch({
    type: "thread.create",
    commandId: CommandId.make(`create:${threadId}`),
    threadId,
    projectId: ProjectId.make("project-1"),
    title: "New thread",
    modelSelection: { instanceId, model: "gpt-5.1-codex" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    createdBy: "user",
    creationSource: "web",
  });

const send = (threadId, text, dispatchMode) =>
  dispatch({
    type: "message.dispatch",
    commandId: CommandId.make(`send:${threadId}:${text}`),
    threadId,
    messageId: MessageId.make(`message:${threadId}:${text}`),
    text,
    attachments: [],
    dispatchMode,
    createdBy: "user",
    creationSource: "web",
  });

const projection = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    return yield* orchestrator.getThreadProjection(threadId);
  });
const runOf = (threadId, text) =>
  projection(threadId).pipe(
    Effect.map((current) =>
      current.runs.find((run) => run.userMessageId === `message:${threadId}:${text}`),
    ),
  );

const deferred = { type: "defer_start", workspaceStrategy: { type: "worktree", baseRef: "main" } };
const preparing = (threadId) =>
  Effect.gen(function* () {
    yield* create(threadId);
    yield* send(threadId, "first", deferred);
  });
const preparedCommand = (type, extra = {}) => (threadId) =>
  Effect.map(runOf(threadId, "first"), (run) => ({
    type,
    commandId: CommandId.make(`${type}:${threadId}`),
    threadId,
    runId: run.id,
    ...extra,
  }));
const failure = {
  class: "provider_error",
  message: "git worktree add failed",
  code: null,
  retryable: null,
};
const failed = (threadId) =>
  Effect.gen(function* () {
    yield* preparing(threadId);
    const command = yield* preparedCommand("prepared-run.fail", { failure })(threadId);
    yield* dispatch({ ...command, commandId: CommandId.make(`setup-fail:${threadId}`) });
  });

const sessionId = ProviderSessionId.make("session:capture");
const attachSession = (threadId) =>
  apply({
    type: "provider-session.attached",
    threadId,
    payload: {
      id: sessionId,
      driver,
      providerInstanceId: instanceId,
      status: "ready",
      cwd: WORKSPACE,
      model: "gpt-5.1-codex",
      capabilities: CodexProviderCapabilitiesV2,
      createdAt: instant(),
      updatedAt: instant(),
      lastError: null,
    },
  });

// A pending request with its node and the turn item that shows it.
const seedRequest = (threadId, options) =>
  Effect.gen(function* () {
    const run = yield* runOf(threadId, "first");
    const runId = options.withRun ? run.id : null;
    const requestId = RuntimeRequestId.make(options.id);
    const nodeId = NodeId.make(`node:${options.id}`);
    yield* apply({
      type: "runtime-request.updated",
      threadId,
      payload: {
        id: requestId,
        nodeId,
        providerTurnId: null,
        nativeRequestRef: null,
        kind: options.kind,
        status: options.status ?? "pending",
        responseCapability: options.capability,
        createdAt: instant(),
        resolvedAt: null,
      },
    });
    if (options.node === false) return;
    yield* apply({
      type: "node.updated",
      threadId,
      ...(runId === null ? {} : { runId }),
      payload: {
        id: nodeId,
        threadId,
        runId,
        parentNodeId: null,
        rootNodeId: nodeId,
        kind: options.kind === "user_input" ? "user_input_request" : "approval_request",
        status: "waiting",
        countsForRun: false,
        providerThreadId: runId === null ? null : run.providerThreadId,
        providerTurnId: null,
        nativeItemRef: null,
        runtimeRequestId: requestId,
        checkpointScopeId: null,
        startedAt: instant(),
        completedAt: null,
      },
    });
    if (options.item === false) return;
    const base = {
      id: TurnItemId.make(`item:${options.id}`),
      threadId,
      runId,
      nodeId,
      providerThreadId: runId === null ? null : run.providerThreadId,
      providerTurnId: null,
      nativeItemRef: null,
      parentItemId: null,
      ordinal: 40,
      status: "waiting",
      title: null,
      startedAt: instant(),
      completedAt: null,
      updatedAt: instant(),
    };
    yield* apply({
      type: "turn-item.updated",
      threadId,
      ...(runId === null ? {} : { runId }),
      payload:
        options.kind === "user_input"
          ? {
              ...base,
              type: "user_input_request",
              requestId,
              questions: ["color", "size"].map((id) => ({
                id,
                header: id,
                question: `Which ${id}?`,
                options: [],
              })),
            }
          : {
              ...base,
              type: "approval_request",
              requestId,
              requestKind: "command",
              detail: "rm -rf build",
            },
    });
  });
const live = (supportsFeedback) => ({
  type: "live",
  providerSessionId: sessionId,
  ...(supportsFeedback === undefined ? {} : { supportsFeedback }),
});
const withRequest = (options, extra = () => Effect.void) => (threadId) =>
  Effect.gen(function* () {
    yield* create(threadId);
    yield* send(threadId, "first", { type: "start_immediately" });
    if (options.session !== false) yield* attachSession(threadId);
    yield* seedRequest(threadId, options);
    yield* extra(threadId);
  });
const respond = (requestId, extra = {}) => (threadId) =>
  Effect.succeed({
    type: "runtime-request.respond",
    commandId: CommandId.make(`respond:${threadId}`),
    threadId,
    requestId: RuntimeRequestId.make(requestId),
    ...extra,
  });

const capture = (label, threadId, prepare, command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const eventStore = yield* EventStore.EventStoreV2;
    const sql = yield* SqlClient.SqlClient;
    yield* prepare(threadId);
    const before = yield* orchestrator.getThreadProjection(threadId).pipe(
      Effect.map(encodeProjection),
      Effect.orElseSucceed(() => null),
    );
    const afterSequence = yield* eventStore.latestSequence({ threadId });
    const queued = new Set(
      (yield* sql`SELECT effect_id FROM orchestration_v2_effect_outbox`).map((row) => row.effect_id),
    );
    const dispatched = yield* command(threadId);
    const outcome = yield* dispatch(dispatched).pipe(
      Effect.map(() => ({ accepted: true })),
      Effect.catch((error) =>
        Effect.succeed({
          accepted: false,
          error: {
            tag: error._tag,
            message: error.message,
            detail: userFacingDispatchErrorMessage(error) ?? null,
          },
        }),
      ),
    );
    const events = yield* eventStore.read({ threadId, afterSequence }).pipe(Stream.runCollect);
    const effects = (yield* sql`
      SELECT effect_id, payload_json FROM orchestration_v2_effect_outbox
      ORDER BY created_at, rowid`).filter((row) => !queued.has(row.effect_id));
    return {
      label,
      ...outcome,
      now: new Date(clockMillis).toISOString(),
      command: dispatched,
      before,
      events: Array.from(events, ({ event }) => encodeEvent(event)),
      effects: effects.map((row) => ({ id: row.effect_id, request: JSON.parse(row.payload_json) })),
    };
  });

const thread = (name) => ThreadId.make(`thread:${name}`);

const cases = Effect.gen(function* () {
  return [
    yield* capture(
      "prepared-run.progress names the worktree phase",
      thread("progress-worktree"),
      preparing,
      preparedCommand("prepared-run.progress", { phase: "worktree" }),
    ),
    yield* capture(
      "prepared-run.progress names the setup phase",
      thread("progress-setup"),
      preparing,
      preparedCommand("prepared-run.progress", { phase: "setup" }),
    ),
    yield* capture(
      "prepared-run.release opens the checkpoint scope and starts the turn",
      thread("release"),
      preparing,
      preparedCommand("prepared-run.release"),
    ),
    yield* capture(
      "prepared-run.fail fails the run and records the error",
      thread("fail"),
      preparing,
      preparedCommand("prepared-run.fail", {
        failure: { ...failure, code: "ignored", retryable: true },
      }),
    ),
    yield* capture(
      "prepared-run.progress refuses a run that already started",
      thread("progress-started"),
      (threadId) =>
        Effect.gen(function* () {
          yield* preparing(threadId);
          const release = yield* preparedCommand("prepared-run.release")(threadId);
          yield* dispatch({ ...release, commandId: CommandId.make(`setup-release:${threadId}`) });
        }),
      preparedCommand("prepared-run.progress", { phase: "setup" }),
    ),
    yield* capture(
      "prepared-run.release refuses an unknown run",
      thread("release-unknown"),
      preparing,
      (threadId) =>
        Effect.succeed({
          type: "prepared-run.release",
          commandId: CommandId.make(`prepared-run.release:${threadId}`),
          threadId,
          runId: contracts.RunId.make("run:missing"),
        }),
    ),
    yield* capture(
      "prepared-run.progress refuses a thread that does not exist",
      thread("progress-missing"),
      () => Effect.void,
      (threadId) =>
        Effect.succeed({
          type: "prepared-run.progress",
          commandId: CommandId.make(`prepared-run.progress:${threadId}`),
          threadId,
          runId: contracts.RunId.make("run:missing"),
          phase: "worktree",
        }),
    ),
    yield* capture(
      "prepared-run.retry restarts a failed preparation and releases its held queue",
      thread("retry"),
      (threadId) =>
        Effect.gen(function* () {
          yield* preparing(threadId);
          yield* send(threadId, "second", { type: "queue_after_active" });
          const command = yield* preparedCommand("prepared-run.fail", { failure })(threadId);
          yield* dispatch({ ...command, commandId: CommandId.make(`setup-fail:${threadId}`) });
          const second = yield* runOf(threadId, "second");
          yield* apply({
            type: "run.updated",
            threadId,
            runId: second.id,
            payload: { ...second, queueHeld: true },
          });
        }),
      preparedCommand("prepared-run.retry"),
    ),
    yield* capture(
      "prepared-run.retry refuses a preparation that has not failed",
      thread("retry-preparing"),
      preparing,
      preparedCommand("prepared-run.retry"),
    ),
    yield* capture(
      "prepared-run.retry releases a send held behind the failed preparation",
      thread("retry-held"),
      (threadId) =>
        Effect.gen(function* () {
          yield* failed(threadId);
          yield* send(threadId, "other", { type: "start_immediately" });
        }),
      preparedCommand("prepared-run.retry"),
    ),
    yield* capture(
      "prepared-run.retry refuses while another run is active",
      thread("retry-busy"),
      (threadId) =>
        Effect.gen(function* () {
          yield* failed(threadId);
          yield* send(threadId, "other", { type: "start_immediately" });
          const other = yield* runOf(threadId, "other");
          yield* apply({
            type: "run.updated",
            threadId,
            runId: other.id,
            payload: { ...other, status: "starting", queuePosition: null, queueHeld: false },
          });
        }),
      preparedCommand("prepared-run.retry"),
    ),
    yield* capture(
      "prepared-run.retry refuses an archived thread",
      thread("retry-archived"),
      (threadId) =>
        Effect.gen(function* () {
          yield* failed(threadId);
          yield* dispatch({
            type: "thread.archive",
            commandId: CommandId.make(`archive:${threadId}`),
            threadId,
          });
        }),
      preparedCommand("prepared-run.retry"),
    ),
    yield* capture(
      "prepared-run.retry restarts a preparation Stop interrupted",
      thread("retry-interrupted"),
      (threadId) =>
        Effect.gen(function* () {
          yield* preparing(threadId);
          const run = yield* runOf(threadId, "first");
          yield* dispatch({
            type: "run.interrupt",
            commandId: CommandId.make(`setup-interrupt:${threadId}`),
            threadId,
            runId: run.id,
          });
        }),
      preparedCommand("prepared-run.retry"),
    ),
    yield* capture(
      "runtime-request.respond accepts a live approval",
      thread("approve"),
      withRequest({ id: "approve", kind: "command", capability: live(), withRun: true }),
      respond("approve", { decision: "accept" }),
    ),
    yield* capture(
      "runtime-request.respond declines a live approval with feedback",
      thread("feedback"),
      withRequest({ id: "feedback", kind: "command", capability: live(true), withRun: true }),
      respond("feedback", { decision: "decline", feedback: "  Run it in a safer way.  " }),
    ),
    yield* capture(
      "runtime-request.respond refuses feedback the approval does not take",
      thread("feedback-unsupported"),
      withRequest({ id: "nofeedback", kind: "command", capability: live(false) }),
      respond("nofeedback", { decision: "decline", feedback: "No." }),
    ),
    yield* capture(
      "runtime-request.respond refuses blank feedback",
      thread("feedback-blank"),
      withRequest({ id: "blank", kind: "command", capability: live(true) }),
      respond("blank", { decision: "decline", feedback: " \n " }),
    ),
    yield* capture(
      "runtime-request.respond answers a live question and wakes a snoozed thread",
      thread("answer-live"),
      withRequest(
        { id: "question", kind: "user_input", capability: live(), withRun: true },
        (threadId) =>
          dispatch({
            type: "thread.snooze",
            commandId: CommandId.make(`snooze:${threadId}`),
            threadId,
            snoozedUntil: "2099-07-25T09:00:00.000Z",
          }),
      ),
      respond("question", { answers: { color: "Blue", size: { answers: ["Large"] } } }),
    ),
    yield* capture(
      "runtime-request.respond refuses an answer to no question",
      thread("answer-unknown-key"),
      withRequest({ id: "unknown-key", kind: "user_input", capability: live() }),
      respond("unknown-key", { answers: { color: "Blue", shape: "Round" } }),
    ),
    yield* capture(
      "runtime-request.respond refuses an answer that is not text",
      thread("answer-invalid"),
      withRequest({ id: "invalid", kind: "user_input", capability: live() }),
      respond("invalid", { answers: { color: 42 } }),
    ),
    yield* capture(
      "runtime-request.respond refuses an unknown request",
      thread("respond-unknown"),
      withRequest({ id: "known", kind: "command", capability: live() }),
      respond("unknown", { decision: "accept" }),
    ),
    yield* capture(
      "runtime-request.respond refuses a request already answered",
      thread("respond-resolved"),
      withRequest({ id: "done", kind: "command", capability: live(), status: "resolved" }),
      respond("done", { decision: "accept" }),
    ),
    yield* capture(
      "runtime-request.respond refuses a request that cannot resume",
      thread("respond-not-resumable"),
      withRequest({
        id: "gone",
        kind: "command",
        capability: { type: "not_resumable", reason: "The provider restarted before you answered." },
      }),
      respond("gone", { decision: "accept" }),
    ),
    yield* capture(
      "runtime-request.respond refuses a session this thread does not hold",
      thread("respond-no-session"),
      withRequest({ id: "orphan", kind: "command", capability: live(), session: false }),
      respond("orphan", { decision: "accept" }),
    ),
    yield* capture(
      "runtime-request.respond without a node or item resolves the request alone",
      thread("respond-bare"),
      withRequest({ id: "bare", kind: "command", capability: live(), node: false }),
      respond("bare", { decision: "acceptForSession" }),
    ),
    yield* capture(
      "runtime-request.respond cancels a question answered by message",
      thread("message-cancel"),
      withRequest({ id: "async-cancel", kind: "user_input", capability: { type: "message" } }),
      respond("async-cancel", { decision: "cancel" }),
    ),
    yield* capture(
      "runtime-request.respond refuses a message answer with no question",
      thread("message-no-item"),
      withRequest({
        id: "async-missing",
        kind: "user_input",
        capability: { type: "message" },
        item: false,
      }),
      respond("async-missing", { answers: { color: "Blue" } }),
    ),
    yield* capture(
      "runtime-request.delivery.fail records the unconfirmed answer",
      thread("delivery-fail"),
      withRequest({ id: "delivered", kind: "command", capability: live(), withRun: true }),
      (threadId) =>
        Effect.succeed({
          type: "runtime-request.delivery.fail",
          commandId: CommandId.make(`delivery-fail:${threadId}`),
          threadId,
          requestId: RuntimeRequestId.make("delivered"),
        }),
    ),
    yield* capture(
      "runtime-request.delivery.fail without a node records nothing",
      thread("delivery-fail-bare"),
      withRequest({ id: "bare", kind: "command", capability: live(), node: false }),
      (threadId) =>
        Effect.succeed({
          type: "runtime-request.delivery.fail",
          commandId: CommandId.make(`delivery-fail:${threadId}`),
          threadId,
          requestId: RuntimeRequestId.make("bare"),
        }),
    ),
    yield* capture(
      "provider-session.detach detaches a session the thread holds",
      thread("detach"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* attachSession(threadId);
        }),
      (threadId) =>
        Effect.succeed({
          type: "provider-session.detach",
          commandId: CommandId.make(`detach:${threadId}`),
          threadId,
          providerSessionId: sessionId,
          reason: "Switching providers.",
        }),
    ),
    yield* capture(
      "provider-session.detach without a reason",
      thread("detach-plain"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* attachSession(threadId);
        }),
      (threadId) =>
        Effect.succeed({
          type: "provider-session.detach",
          commandId: CommandId.make(`detach:${threadId}`),
          threadId,
          providerSessionId: sessionId,
        }),
    ),
    yield* capture(
      "provider-session.detach refuses a session the thread does not hold",
      thread("detach-unknown"),
      create,
      (threadId) =>
        Effect.succeed({
          type: "provider-session.detach",
          commandId: CommandId.make(`detach:${threadId}`),
          threadId,
          providerSessionId: ProviderSessionId.make("session:elsewhere"),
        }),
    ),
  ];
});

const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
const text = JSON.stringify(captured, null, 2);
if (out === undefined) console.log(text);
else writeFileSync(resolve(out), `${text}\n`);
