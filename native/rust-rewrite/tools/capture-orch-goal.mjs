// Capture `/goal` messages from the original orchestrator, so the Rust tests in
// `tests/orch_goal.rs` compare against what it really emits: which drivers take a
// goal command natively, the controls a Claude thread refuses, and the text a
// provider without native goals treats as an ordinary message.
//
// The layer is the one `capture-orch-message.mjs` uses: an in-memory database,
// a Codex adapter that is never asked to run, no effect worker, a fixed clock
// and one workspace. Each case builds a thread, records its projection,
// dispatches one command, and writes the command, the events it stored (with
// the command id each carries, empty for a system write), the effects it
// queued, or the error it failed with. Run from the original checkout's
// `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-goal.mjs \
//     native/rust-rewrite/server/fixtures/orch-goal-capture.json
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
const { ClaudeProviderCapabilitiesV2 } = await src("orchestration-v2/Adapters/ClaudeAdapterV2.ts");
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

export const WORKSPACE = "/capture-workspace";
const instanceId = contracts.ProviderInstanceId.make("codex");
const adapterFor = (id, driver, capabilities = CodexProviderCapabilitiesV2) => ({
  instanceId: contracts.ProviderInstanceId.make(id),
  driver: contracts.ProviderDriverKind.make(driver),
  getCapabilities: () => Effect.succeed(capabilities),
  planSelectionTransition: () => Effect.succeed({ type: "apply_on_next_turn" }),
  openSession: () => Effect.die("Runs here never reach a provider"),
});
const adapters = [
  adapterFor("codex", "codex"),
  adapterFor("claudeAgent", "claudeAgent", ClaudeProviderCapabilitiesV2),
  adapterFor("cursor", "cursor", {
    ...CodexProviderCapabilitiesV2,
    sessions: { ...CodexProviderCapabilitiesV2.sessions, supportsMultipleProviderThreadsPerSession: false },
  }),
];
const database = SqlitePersistence.layerMemory;
const layer = ThreadManagementService.layer.pipe(
  Layer.provideMerge(
    Layer.mergeAll(
      database,
      ProjectionStore.layer.pipe(Layer.provide(NodeCrypto.layerDigest), Layer.provide(database)),
      EventStore.layer.pipe(Layer.provide(database)),
      EffectOutbox.layer.pipe(Layer.provide(database)),
      ProviderReplayHarness.layerWithRegistry(
        { name: "capture-orch-lifecycle", runtimePolicyOverride: { cwd: WORKSPACE } },
        ProviderAdapterRegistry.layerFromAdapters(adapters),
        { databaseLayer: database, runEffectWorker: false },
      ),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(CommandReceiptStore.layer.pipe(Layer.provide(database))),
);

const { CommandId, ThreadId, ProjectId, MessageId, EventId } = contracts;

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

const createCommand = (threadId, extra = {}) => ({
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
  ...extra,
});
const create = (threadId, extra) => dispatch(createCommand(threadId, extra));

const message = (threadId, text, extra = {}) => ({
  type: "message.dispatch",
  commandId: CommandId.make(`send:${threadId}:${text}`),
  threadId,
  messageId: MessageId.make(`message:${threadId}:${text}`),
  text,
  attachments: [],
  dispatchMode: { type: "start_immediately" },
  createdBy: "user",
  creationSource: "web",
  ...extra,
});
const send = (threadId, text, extra) => dispatch(message(threadId, text, extra));

const complete = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const projection = yield* orchestrator.getThreadProjection(threadId);
    const run = projection.runs.findLast((candidate) => candidate.status === "starting");
    clockMillis += 1_000;
    const instant = DateTime.makeUnsafe(clockMillis);
    yield* projections.apply({
      id: EventId.make(`event:${threadId}:completed:${run.id}`),
      type: "run.updated",
      threadId,
      runId: run.id,
      occurredAt: instant,
      payload: { ...run, status: "completed", startedAt: instant, completedAt: instant },
    });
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
    const dispatched = command(threadId);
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
      events: Array.from(events, ({ event, commandId }) => ({
        commandId: commandId ?? null,
        event: encodeEvent(event),
      })),
      effects: effects.map((row) => ({ id: row.effect_id, request: JSON.parse(row.payload_json) })),
    };
  });

const thread = (name) => ThreadId.make(`thread:${name}`);
const nothing = () => Effect.void;
const image = {
  type: "image",
  id: "capture-image-1",
  name: "screen.png",
  mimeType: "image/png",
  sizeBytes: 2048,
};

// Edits one run's record as an update the orchestrator never sees, so a run ends, fails or
// is held without a provider: the capture drains what the command finds, not what a reaction
// to the update did.
const rewrite = (ordinal, change) => (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const projection = yield* orchestrator.getThreadProjection(threadId);
    const run = projection.runs.find((candidate) => candidate.ordinal === ordinal);
    clockMillis += 1_000;
    const instant = DateTime.makeUnsafe(clockMillis);
    yield* projections.apply({
      id: EventId.make(`event:${threadId}:rewrite:${run.id}:${clockMillis}`),
      type: "run.updated",
      threadId,
      runId: run.id,
      occurredAt: instant,
      payload: { ...run, ...change(instant) },
    });
  });
const completed = (ordinal) =>
  rewrite(ordinal, (instant) => ({ status: "completed", startedAt: instant, completedAt: instant }));
const held = (ordinal) => rewrite(ordinal, () => ({ queueHeld: true }));

// A failed run with the error item its root node carries, as a provider's failure writes it.
const failed = (ordinal, failure) => (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    yield* rewrite(ordinal, (instant) => ({
      status: "failed",
      startedAt: instant,
      completedAt: instant,
    }))(threadId);
    const projection = yield* orchestrator.getThreadProjection(threadId);
    const run = projection.runs.find((candidate) => candidate.ordinal === ordinal);
    const instant = DateTime.makeUnsafe(clockMillis);
    yield* projections.apply({
      id: EventId.make(`event:${threadId}:failure:${run.id}`),
      type: "turn-item.updated",
      threadId,
      runId: run.id,
      nodeId: run.rootNodeId,
      occurredAt: instant,
      payload: {
        id: `turn-item:run:${run.id}:signal:failure`,
        threadId,
        runId: run.id,
        nodeId: run.rootNodeId,
        providerThreadId: run.providerThreadId,
        providerTurnId: null,
        nativeItemRef: null,
        parentItemId: null,
        ordinal: 900,
        status: "failed",
        title: "Provider error",
        startedAt: instant,
        completedAt: instant,
        updatedAt: instant,
        type: "error",
        failure,
      },
    });
  });

const steps = (...prepared) => (threadId) =>
  Effect.gen(function* () {
    for (const step of prepared) yield* step(threadId);
  });
const created = (threadId) => create(threadId);
const sending = (text, extra) => (threadId) => send(threadId, text, extra);
const queued = (text, extra) =>
  sending(text, { dispatchMode: { type: "queue_after_active" }, ...extra });
const resume = (threadId) => ({
  type: "queue.resume",
  commandId: CommandId.make(`resume:${threadId}`),
  threadId,
});
const startQueued = (ordinal) => (threadId) => ({
  type: "queued-run.start",
  commandId: CommandId.make(`start:${threadId}:${ordinal}`),
  threadId,
  runId: contracts.RunId.make(`run:thread:${encodeURIComponent(threadId)}:ordinal:${ordinal}`),
});
const sendMessage = (text, extra) => (threadId) => message(threadId, text, extra);

const providerError = {
  class: "provider_error",
  message: "The provider stopped.",
  code: null,
  retryable: null,
};
const usageLimit = {
  class: "usage_limit",
  message: "You hit your usage limit.",
  code: null,
  retryable: null,
};

// One running run with one message queued behind it.
const claude = contracts.ProviderInstanceId.make("claudeAgent");
const cursor = contracts.ProviderInstanceId.make("cursor");
const onClaude = (threadId) =>
  create(threadId, { modelSelection: { instanceId: claude, model: "claude-sonnet-4-5" } });
const onCursor = (threadId) =>
  create(threadId, { modelSelection: { instanceId: cursor, model: "auto" } });
const idle = [created, sending("one"), completed(1)];

const cases = Effect.gen(function* () {
  return [
    yield* capture(
      "a goal objective on a thread that has no run starts it like any message",
      thread("fresh-set"),
      created,
      sendMessage("/goal ship the port"),
    ),
    yield* capture(
      "a goal objective after a finished run starts a run",
      thread("idle-set"),
      steps(...idle),
      sendMessage("/goal ship the port"),
    ),
    yield* capture(
      "a bare goal command shows the goal",
      thread("idle-show"),
      steps(...idle),
      sendMessage("/goal"),
    ),
    yield* capture(
      "goal clear after a finished run starts a run",
      thread("idle-clear"),
      steps(...idle),
      sendMessage("/goal clear"),
    ),
    yield* capture(
      "goal pause on a Codex thread starts a run",
      thread("idle-pause"),
      steps(...idle),
      sendMessage("/goal pause"),
    ),
    yield* capture(
      "a queued goal objective after a finished run starts a run",
      thread("idle-queued"),
      steps(...idle),
      sendMessage("/goal ship the port", { dispatchMode: { type: "queue_after_active" } }),
    ),
    yield* capture(
      "goal text with an attachment is an ordinary prompt",
      thread("attached"),
      steps(...idle),
      sendMessage("/goal clear", { attachments: [image] }),
    ),
    yield* capture(
      "goal pause on a Claude thread is refused",
      thread("claude-pause"),
      steps(onClaude),
      sendMessage("/goal pause"),
    ),
    yield* capture(
      "goal resume on a Claude thread is refused",
      thread("claude-resume"),
      steps(onClaude),
      sendMessage("/goal resume"),
    ),
    yield* capture(
      "goal clear on a Claude thread starts a run",
      thread("claude-clear"),
      steps(onClaude),
      sendMessage("/goal clear"),
    ),
    yield* capture(
      "a goal objective on a Claude thread starts a run",
      thread("claude-set"),
      steps(onClaude),
      sendMessage("/goal ship the port"),
    ),
    yield* capture(
      "goal text on a provider without native goals is an ordinary message",
      thread("cursor-set"),
      steps(onCursor),
      sendMessage("/goal pause"),
    ),
  ];
});

// A long run of one character is written as `{ "$repeat": char, "count": n }`, which the
// Rust test expands, so an over-limit case does not put 120,000 characters in the fixture.
const compact = (_key, value) =>
  typeof value === "string" && value.length > 1_000 && value === value[0].repeat(value.length)
    ? { $repeat: value[0], count: value.length }
    : value;
const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
const text = JSON.stringify(captured, compact, 2);
if (out === undefined) console.log(text);
else writeFileSync(resolve(out), `${text}\n`);
