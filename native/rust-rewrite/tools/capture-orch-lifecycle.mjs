// Capture message and turn lifecycle plans from the original orchestrator, so
// the Rust tests in `tests/orch_lifecycle.rs` compare against what it really
// emits: `thread.create` carrying its first message, and the queue drain that
// starts the next queued run.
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
//     native/rust-rewrite/tools/capture-orch-lifecycle.mjs \
//     native/rust-rewrite/server/fixtures/orch-lifecycle-capture.json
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
const first = (threadId, extra = {}) => ({
  messageId: MessageId.make(`message:${threadId}:first`),
  text: "hello",
  attachments: [],
  ...extra,
});
const createWithMessage = (initial, extra = {}) => (threadId) =>
  createCommand(threadId, { initialMessage: first(threadId, initial), ...extra });

const image = {
  type: "image",
  id: "capture-image-1",
  name: "screen.png",
  mimeType: "image/png",
  sizeBytes: 2048,
};

const cases = Effect.gen(function* () {
  return [
    yield* capture(
      "a thread created with a first message starts its first run",
      thread("first"),
      nothing,
      createWithMessage({}),
    ),
    yield* capture(
      "a first message with a title seed names the thread and generates a title",
      thread("seed"),
      nothing,
      createWithMessage({ text: "fix the login bug", titleSeed: "Fix the login bug" }),
    ),
    yield* capture(
      "a first message carries its attachments and context",
      thread("attachments"),
      nothing,
      createWithMessage({
        attachments: [image],
        context: { version: 1, records: [] },
      }),
    ),
    yield* capture(
      "an agent's first message from a scheduled task keeps its sender",
      thread("scheduled"),
      nothing,
      createWithMessage(
        {
          scheduledTaskId: contracts.ScheduledTaskId.make("task-1"),
          senderThreadId: thread("sender"),
        },
        { createdBy: "agent", creationSource: "server" },
      ),
    ),
    yield* capture(
      "a first goal command is refused or started as the original decides",
      thread("goal"),
      nothing,
      createWithMessage({ text: "/goal ship it" }),
    ),
    yield* capture(
      "a first message over the input limit is refused with the thread",
      thread("long"),
      nothing,
      (threadId) =>
        createCommand(threadId, {
          initialMessage: { ...first(threadId), text: "x".repeat(120_001) },
        }),
    ),
    yield* capture(
      "a first message for a thread that exists is refused",
      thread("existing"),
      (threadId) => create(threadId),
      (threadId) => ({
        ...createWithMessage({})(threadId),
        commandId: CommandId.make(`again:${threadId}`),
      }),
    ),
    yield* capture(
      "a thread created without a first message is only created",
      thread("bare"),
      nothing,
      (threadId) => createCommand(threadId),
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
