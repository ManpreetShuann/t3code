// Capture the queue drain from the original orchestrator, so the Rust tests in
// `tests/orch_queue_drain.rs` compare against what it really emits: the queued
// run a send, `queue.resume` or `queued-run.start` finds waiting once its thread
// is idle, and the holds and refusals around it.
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
//     native/rust-rewrite/tools/capture-orch-queue-drain.mjs \
//     native/rust-rewrite/server/fixtures/orch-queue-drain-capture.json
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

export const WORKSPACE = "/capture-workspace";
const instanceId = contracts.ProviderInstanceId.make("codex");
const adapter = {
  instanceId,
  driver: contracts.ProviderDriverKind.make("codex"),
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
        { name: "capture-orch-lifecycle", runtimePolicyOverride: { cwd: WORKSPACE } },
        ProviderAdapterRegistry.layerFromAdapters([adapter]),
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
const waiting = [created, sending("one"), queued("two")];

const cases = Effect.gen(function* () {
  return [
    yield* capture(
      "a send after the run ended starts the waiting queued run before it",
      thread("send-start"),
      steps(...waiting, completed(1)),
      sendMessage("three"),
    ),
    yield* capture(
      "a queued send after the run ended starts the waiting queued run before it",
      thread("send-queue"),
      steps(...waiting, completed(1)),
      sendMessage("three", { dispatchMode: { type: "queue_after_active" } }),
    ),
    yield* capture(
      "a queued message that names the thread's own model starts on it",
      thread("named"),
      steps(
        created,
        sending("one"),
        queued("two", { modelSelection: { instanceId, model: "gpt-5.1-codex" } }),
        completed(1),
      ),
      sendMessage("three"),
    ),
    yield* capture(
      "a queued message with attachments and context starts with them",
      thread("attached"),
      steps(
        created,
        sending("one"),
        queued("two", { attachments: [image], context: { version: 1, records: [] } }),
        completed(1),
      ),
      sendMessage("three"),
    ),
    yield* capture(
      "two queued messages start one at a time, the first in order",
      thread("two-queued"),
      steps(...waiting, queued("three"), completed(1)),
      sendMessage("four"),
    ),
    yield* capture(
      "resuming a held queue starts its first message",
      thread("resume"),
      steps(...waiting, held(2), completed(1)),
      resume,
    ),
    yield* capture(
      "resuming a held queue of two releases both and starts the first",
      thread("resume-two"),
      steps(...waiting, queued("three"), held(2), held(3), completed(1)),
      resume,
    ),
    yield* capture(
      "starting one queued message now starts that one ahead of the others",
      thread("start-one"),
      steps(...waiting, queued("three"), held(2), held(3), completed(1)),
      startQueued(3),
    ),
    yield* capture(
      "starting a queued message now while a run is active is refused",
      thread("start-active"),
      steps(...waiting, held(2)),
      startQueued(2),
    ),
    yield* capture(
      "a provider failure holds every queued message when a send finds the run failed",
      thread("failed"),
      steps(...waiting, queued("three"), failed(1, providerError)),
      sendMessage("four"),
    ),
    yield* capture(
      "a usage limit leaves the queue alone when a send finds the run failed",
      thread("limited"),
      steps(...waiting, failed(1, usageLimit)),
      sendMessage("three"),
    ),
    yield* capture(
      "resuming after a usage limit is refused",
      thread("limited-resume"),
      steps(...waiting, held(2), failed(1, usageLimit)),
      resume,
    ),
    yield* capture(
      "resuming after another failure starts the queue",
      thread("failed-resume"),
      steps(...waiting, held(2), failed(1, providerError)),
      resume,
    ),
    yield* capture(
      "resuming an empty queue only touches the thread",
      thread("empty-resume"),
      steps(created, sending("one"), completed(1)),
      resume,
    ),
    yield* capture(
      "a send finds nothing to drain while the queue is held",
      thread("held-send"),
      steps(...waiting, held(2), completed(1)),
      sendMessage("three"),
    ),
  ];
});

// A long run of one character is written as `{ "$repeat": char, "count": n }`, which the
// Rust test expands, so the over-limit case does not put 120,000 characters in the fixture.
const compact = (_key, value) =>
  typeof value === "string" && value.length > 1_000 && value === value[0].repeat(value.length)
    ? { $repeat: value[0], count: value.length }
    : value;
const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
const text = JSON.stringify(captured, compact, 2);
if (out === undefined) console.log(text);
else writeFileSync(resolve(out), `${text}\n`);
