// Capture run-control plans from the original orchestrator, so the Rust
// decider tests in `tests/orch_run.rs` compare against what it really emits.
//
// Each case builds a thread through the original `OrchestratorV2` on an
// in-memory database (the layer `ThreadStop.test.ts` uses, with no provider
// ever reached), records the thread projection, dispatches one command, and
// writes the projection, command, the events it stored and the effects it
// queued. Run from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-run.mjs \
//     native/rust-rewrite/server/fixtures/orch-run-capture.json
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const src = (path) => import(pathToFileURL(`${server}/src/${path}`).href);
const require = createRequire(`${server}/package.json`);
const pkg = (name) => import(pathToFileURL(require.resolve(name)).href);
const contracts = await import(pathToFileURL(resolve(server, "../../packages/contracts/src/index.ts")).href);

const Effect = await pkg("effect/Effect");
const Layer = await pkg("effect/Layer");
const Schema = await pkg("effect/Schema");
const Stream = await pkg("effect/Stream");
const SqlClient = await pkg("effect/sql/SqlClient");
const DateTime = await pkg("effect/DateTime");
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

const { OrchestrationV2DomainEvent, OrchestrationV2ThreadProjection } = contracts;
const encodeEvent = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2DomainEvent));
const encodeProjection = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadProjection));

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
        { name: "capture-orch-run" },
        ProviderAdapterRegistry.layerFromAdapters([adapter]),
        { databaseLayer: database, runEffectWorker: false },
      ),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(CommandReceiptStore.layer.pipe(Layer.provide(database))),
);

const { CommandId, ThreadId, ProjectId, MessageId, EventId } = contracts;

const setup = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    yield* orchestrator.dispatch({
      type: "thread.create",
      commandId: CommandId.make(`create:${threadId}`),
      threadId,
      projectId: ProjectId.make("project-1"),
      title: "Capture",
      modelSelection: { instanceId, model: "gpt-5.1-codex" },
      runtimeMode: "full-access",
      interactionMode: "default",
      branch: null,
      worktreePath: null,
      createdBy: "user",
      creationSource: "web",
    });
    yield* orchestrator.dispatch({
      type: "thread.pull-request.watch",
      commandId: CommandId.make(`watch:${threadId}`),
      threadId,
      host: "github.com",
      repository: "pingdotgg/t3code",
      number: 7,
      watching: true,
      link: { url: "https://github.com/pingdotgg/t3code/pull/7", source: "agent" },
    });
  });

const send = (threadId, text, type) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    yield* orchestrator.dispatch({
      type: "message.dispatch",
      commandId: CommandId.make(`send:${threadId}:${text}`),
      threadId,
      messageId: MessageId.make(`message:${threadId}:${text}`),
      text,
      attachments: [],
      dispatchMode: { type },
      createdBy: "user",
      creationSource: "web",
    });
  });

const complete = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const run = (yield* orchestrator.getThreadProjection(threadId)).runs[0];
    const now = yield* DateTime.now;
    yield* projections.apply({
      id: EventId.make(`event:${threadId}:completed`),
      type: "run.updated",
      threadId,
      runId: run.id,
      occurredAt: now,
      payload: { ...run, status: "completed", startedAt: now, completedAt: now },
    });
  });

const capture = (label, threadId, prepare, command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const eventStore = yield* EventStore.EventStoreV2;
    const sql = yield* SqlClient.SqlClient;
    yield* setup(threadId);
    yield* prepare(threadId);
    const before = encodeProjection(yield* orchestrator.getThreadProjection(threadId));
    const afterSequence = yield* eventStore.latestSequence({ threadId });
    const queued = new Set(
      (yield* sql`SELECT effect_id FROM orchestration_v2_effect_outbox`).map((row) => row.effect_id),
    );
    const dispatched = command(threadId, before);
    const outcome = yield* Effect.exit(orchestrator.dispatch(dispatched));
    const events = yield* eventStore.read({ threadId, afterSequence }).pipe(Stream.runCollect);
    // An interrupted run's checkpoint capture carries its own command id.
    const effects = (yield* sql`
      SELECT effect_id, payload_json FROM orchestration_v2_effect_outbox
      ORDER BY created_at, rowid`).filter((row) => !queued.has(row.effect_id));
    const cancelled = yield* sql`
      SELECT effect_type FROM orchestration_v2_effect_outbox
      WHERE thread_id = ${threadId} AND status = 'cancelled' ORDER BY effect_id`;
    return {
      label,
      accepted: outcome._tag === "Success",
      command: dispatched,
      before,
      events: Array.from(events, ({ event }) => encodeEvent(event)),
      effects: effects.map((row) => ({ id: row.effect_id, request: JSON.parse(row.payload_json) })),
      cancelledEffectTypes: cancelled.map((row) => row.effect_type),
    };
  });

const startedWithQueue = (threadId) =>
  Effect.gen(function* () {
    yield* send(threadId, "first", "start_immediately");
    yield* send(threadId, "second", "queue_after_active");
  });

const cases = Effect.gen(function* () {
  return [
    yield* capture(
      "run.interrupt holds the queue before the provider starts",
      ThreadId.make("thread:interrupt-held"),
      startedWithQueue,
      (threadId, before) => ({
        type: "run.interrupt",
        commandId: CommandId.make("interrupt-held"),
        threadId,
        runId: before.runs[0].id,
        holdQueue: true,
        reason: "Stopped from the capture",
      }),
    ),
    yield* capture(
      "thread.stop interrupts the starting run",
      ThreadId.make("thread:stop-starting"),
      startedWithQueue,
      (threadId) => ({ type: "thread.stop", commandId: CommandId.make("stop-starting"), threadId }),
    ),
    yield* capture(
      "thread.stop marks the settled run and holds the queue",
      ThreadId.make("thread:stop-idle"),
      (threadId) =>
        Effect.gen(function* () {
          yield* startedWithQueue(threadId);
          yield* complete(threadId);
        }),
      (threadId) => ({ type: "thread.stop", commandId: CommandId.make("stop-idle"), threadId }),
    ),
    yield* capture(
      "run.interrupt allows a run that already settled",
      ThreadId.make("thread:interrupt-settled"),
      (threadId) =>
        Effect.gen(function* () {
          yield* send(threadId, "first", "start_immediately");
          yield* complete(threadId);
        }),
      (threadId, before) => ({
        type: "run.interrupt",
        commandId: CommandId.make("interrupt-settled"),
        threadId,
        runId: before.runs[0].id,
        allowAlreadySettled: true,
      }),
    ),
    yield* capture(
      "queue.resume with nothing queued rewrites the thread",
      ThreadId.make("thread:resume-empty"),
      (threadId) =>
        Effect.gen(function* () {
          yield* send(threadId, "first", "start_immediately");
          yield* complete(threadId);
        }),
      (threadId) => ({ type: "queue.resume", commandId: CommandId.make("resume-empty"), threadId }),
    ),
    yield* capture(
      "notification.delivery.accept for a plain message rewrites the thread",
      ThreadId.make("thread:accept-plain"),
      (threadId) => send(threadId, "first", "start_immediately"),
      (threadId) => ({
        type: "notification.delivery.accept",
        commandId: CommandId.make("accept-plain"),
        threadId,
        messageId: MessageId.make(`message:${threadId}:first`),
      }),
    ),
  ];
});

const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
if (out === undefined) console.log(JSON.stringify(captured, null, 2));
else writeFileSync(resolve(out), `${JSON.stringify(captured, null, 2)}\n`);
