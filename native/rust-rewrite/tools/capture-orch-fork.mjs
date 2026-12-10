// Capture fork, merge-back and rollback-failure plans from the original
// orchestrator, so `tests/orch_fork.rs` compares against what it really emits.
//
// Same layer as `capture-orch-run.mjs`, with Thread groups on in the harness. Each case
// builds its threads through the original `OrchestratorV2`, records the
// target's and the source's projections, dispatches one command, and writes
// the events it stored across both threads, or the refusal's tag and the
// detail `userFacingDispatchErrorMessage` reports. Run from the original
// checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-fork.mjs \
//     native/rust-rewrite/server/fixtures/orch-fork-capture.json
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
const Cause = await pkg("effect/Cause");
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
const { userFacingDispatchErrorMessage } = await src("orchestration-v2/UserFacingErrors.ts");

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
        { name: "capture-orch-fork" },
        ProviderAdapterRegistry.layerFromAdapters([adapter]),
        { databaseLayer: database, runEffectWorker: false, threadGroupsEnabled: true },
      ),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(CommandReceiptStore.layer.pipe(Layer.provide(database))),
);

const { CommandId, ThreadId, ProjectId, MessageId, EventId } = contracts;
const CREATED_AT = "2026-12-01T10:00:00.000Z";

// The fixture keeps `createdAt` as the wire's string; the orchestrator takes a decoded DateTime.
const live = (command) =>
  command.createdAt === undefined
    ? command
    : { ...command, createdAt: DateTime.makeUnsafe(command.createdAt) };

const dispatch = (command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    yield* orchestrator.dispatch(live(command));
  });

const create = (threadId, title = "Capture") =>
  dispatch({
    type: "thread.create",
    commandId: CommandId.make(`create:${threadId}`),
    threadId,
    projectId: ProjectId.make("project-1"),
    title,
    modelSelection: { instanceId, model: "gpt-5.1-codex" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    createdBy: "user",
    creationSource: "web",
  });

const send = (threadId, text) =>
  dispatch({
    type: "message.dispatch",
    commandId: CommandId.make(`send:${threadId}:${text}`),
    threadId,
    messageId: MessageId.make(`message:${threadId}:${text}`),
    text,
    attachments: [],
    dispatchMode: { type: "start_immediately" },
    createdBy: "user",
    creationSource: "web",
  });

const complete = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const runs = (yield* orchestrator.getThreadProjection(threadId)).runs;
    const run = runs[runs.length - 1];
    const now = yield* DateTime.now;
    yield* projections.apply({
      id: EventId.make(`event:${threadId}:${run.id}:completed`),
      type: "run.updated",
      threadId,
      runId: run.id,
      occurredAt: now,
      payload: { ...run, status: "completed", startedAt: now, completedAt: now },
    });
    return run.id;
  });

const fork = (sourceThreadId, targetThreadId, sourcePoint, extra = {}) => ({
  type: "thread.fork",
  commandId: CommandId.make(`fork:${targetThreadId}`),
  sourceThreadId,
  targetThreadId,
  sourcePoint,
  createdBy: "user",
  creationSource: "web",
  createdAt: CREATED_AT,
  ...extra,
});

const mergeBack = (sourceThreadId, targetThreadId, runId, commandId) => ({
  type: "thread.merge_back",
  commandId: CommandId.make(commandId),
  sourceThreadId,
  targetThreadId,
  sourcePoint: { type: "run", runId },
  createdBy: "user",
  creationSource: "web",
  createdAt: CREATED_AT,
});

const projectionOf = (threadId) =>
  Effect.gen(function* () {
    if (threadId === undefined) return null;
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projection = yield* Effect.option(orchestrator.getThreadProjection(threadId));
    return projection._tag === "Some" ? encodeProjection(projection.value) : null;
  });

const capture = (label, prepare, command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const eventStore = yield* EventStore.EventStoreV2;
    const sql = yield* SqlClient.SqlClient;
    const prepared = yield* prepare;
    const dispatched = command(prepared);
    const target = dispatched.targetThreadId ?? dispatched.threadId;
    const before = yield* projectionOf(target);
    const source = yield* projectionOf(dispatched.sourceThreadId);
    const afterSequence = yield* eventStore.latestSequence({});
    const queued = new Set(
      (yield* sql`SELECT effect_id FROM orchestration_v2_effect_outbox`).map((row) => row.effect_id),
    );
    const outcome = yield* Effect.exit(orchestrator.dispatch(live(dispatched)));
    const events = yield* eventStore.read({ afterSequence }).pipe(Stream.runCollect);
    const effects = (yield* sql`
      SELECT effect_id, payload_json FROM orchestration_v2_effect_outbox
      ORDER BY created_at, rowid`).filter((row) => !queued.has(row.effect_id));
    const error = outcome._tag === "Failure" ? Cause.squash(outcome.cause) : undefined;
    return {
      label,
      accepted: outcome._tag === "Success",
      ...(error === undefined
        ? {}
        : { error: { tag: error._tag, detail: userFacingDispatchErrorMessage(error) ?? null } }),
      command: dispatched,
      before,
      source,
      events: Array.from(events, ({ event }) => encodeEvent(event)),
      effects: effects.map((row) => ({ id: row.effect_id, request: JSON.parse(row.payload_json) })),
    };
  });

const thread = (name) => ThreadId.make(`thread:${name}`);

const completedSource = (name) =>
  Effect.gen(function* () {
    yield* create(thread(name), "Parent  thread\tfor capture");
    yield* send(thread(name), "first");
    return yield* complete(thread(name));
  });

const forked = (name) =>
  Effect.gen(function* () {
    const parentRun = yield* completedSource(name);
    yield* dispatch(fork(thread(name), thread(`${name}-fork`), { type: "run", runId: parentRun }));
    yield* send(thread(`${name}-fork`), "in the fork");
    return yield* complete(thread(`${name}-fork`));
  });

const cases = Effect.gen(function* () {
  return [
    yield* capture(
      "thread.fork from a completed run groups the ungrouped source",
      completedSource("fork-run"),
      (runId) => fork(thread("fork-run"), thread("fork-run-fork"), { type: "run", runId }),
    ),
    yield* capture(
      "thread.fork side chat before any stable run starts from a digest",
      create(thread("side-chat")),
      () =>
        fork(thread("side-chat"), thread("side-chat-child"), { type: "latest_stable" }, {
          sideChat: true,
          title: "Side question",
        }),
    ),
    yield* capture(
      "thread.fork side chat of a side chat is refused",
      Effect.gen(function* () {
        yield* create(thread("nested-side"));
        yield* dispatch(
          fork(thread("nested-side"), thread("nested-side-child"), { type: "latest_stable" }, {
            sideChat: true,
          }),
        );
      }),
      () =>
        fork(thread("nested-side-child"), thread("nested-side-grandchild"), { type: "latest_stable" }, {
          sideChat: true,
        }),
    ),
    yield* capture(
      "thread.fork with no stable run is refused",
      create(thread("fork-none")),
      () => fork(thread("fork-none"), thread("fork-none-fork"), { type: "latest_stable" }),
    ),
    yield* capture(
      "thread.fork of a run still starting is refused",
      Effect.gen(function* () {
        yield* create(thread("fork-busy"));
        yield* send(thread("fork-busy"), "first");
        const orchestrator = yield* Orchestrator.OrchestratorV2;
        return (yield* orchestrator.getThreadProjection(thread("fork-busy"))).runs[0].id;
      }),
      (runId) => fork(thread("fork-busy"), thread("fork-busy-fork"), { type: "run", runId }),
    ),
    yield* capture(
      "thread.fork onto an existing thread is refused",
      Effect.gen(function* () {
        const runId = yield* completedSource("fork-exists");
        yield* create(thread("fork-exists-taken"));
        return runId;
      }),
      (runId) => fork(thread("fork-exists"), thread("fork-exists-taken"), { type: "run", runId }),
    ),
    yield* capture(
      "thread.merge_back from a completed fork run",
      forked("merge"),
      (runId) => mergeBack(thread("merge-fork"), thread("merge"), runId, "merge-back"),
    ),
    yield* capture(
      "thread.merge_back supersedes the pair's pending merge-back",
      Effect.gen(function* () {
        const runId = yield* forked("merge-again");
        yield* dispatch(mergeBack(thread("merge-again-fork"), thread("merge-again"), runId, "merge-first"));
        return runId;
      }),
      (runId) => mergeBack(thread("merge-again-fork"), thread("merge-again"), runId, "merge-second"),
    ),
    yield* capture(
      "thread.merge_back from a thread that is not a fork is refused",
      Effect.gen(function* () {
        const runId = yield* completedSource("merge-unrelated");
        yield* create(thread("merge-unrelated-target"));
        return runId;
      }),
      (runId) => mergeBack(thread("merge-unrelated"), thread("merge-unrelated-target"), runId, "merge-unrelated"),
    ),
    yield* capture(
      "thread.merge_back into a busy target is refused",
      Effect.gen(function* () {
        const runId = yield* forked("merge-busy");
        yield* send(thread("merge-busy"), "second");
        return runId;
      }),
      (runId) => mergeBack(thread("merge-busy-fork"), thread("merge-busy"), runId, "merge-busy"),
    ),
    yield* capture(
      "checkpoint.rollback.fail for a rollback that is not current is refused",
      create(thread("rollback-fail")),
      () => ({
        type: "checkpoint.rollback.fail",
        commandId: CommandId.make("rollback-fail"),
        threadId: thread("rollback-fail"),
        requestId: CommandId.make("rollback-request"),
        message: "Provider refused the rollback.",
      }),
    ),
    yield* capture(
      "checkpoint.rollback with no active provider thread is refused",
      create(thread("rollback-idle")),
      () => ({
        type: "checkpoint.rollback",
        commandId: CommandId.make("rollback-idle"),
        threadId: thread("rollback-idle"),
        scopeId: "scope-1",
        checkpointId: "checkpoint-1",
        restoreFiles: false,
      }),
    ),
  ];
});

const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
if (out === undefined) console.log(JSON.stringify(captured, null, 2));
else writeFileSync(resolve(out), `${JSON.stringify(captured, null, 2)}\n`);
