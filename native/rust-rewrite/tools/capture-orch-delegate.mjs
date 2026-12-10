// Capture delegated-task plans from the original orchestrator, so
// `tests/orch_delegate.rs` compares against what it really emits.
//
// Same layer as `capture-orch-fork.mjs`. Each case builds a parent thread
// through the original `OrchestratorV2`, shapes its tasks and runs with
// projection updates where no command reaches that state without a provider,
// records the parent's projection, dispatches one `delegated_task.*` command,
// and writes the events it stored and the effects it queued, or the refusal's
// tag and the detail `userFacingDispatchErrorMessage` reports. A case whose
// parent run has a provider thread also records whether the original offered
// the wake to its continuation service, which this server cannot run. Run
// from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-delegate.mjs \
//     native/rust-rewrite/server/fixtures/orch-delegate-capture.json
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
const ProviderContinuationRequests = await import(
  pathToFileURL(resolve(server, "../../packages/provider-core/src/server/ProviderContinuationRequests.ts")).href
);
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

// Every wake the orchestrator offers, so a case can say whether it offered one.
const offered = [];
const continuations = Layer.succeed(ProviderContinuationRequests.ProviderContinuationRequests, {
  offer: (request) => Effect.sync(() => void offered.push(request)),
  take: Effect.never,
});

const database = SqlitePersistence.layerMemory;
const layer = ThreadManagementService.layer.pipe(
  Layer.provideMerge(
    Layer.mergeAll(
      database,
      ProjectionStore.layer.pipe(Layer.provide(NodeCrypto.layerDigest), Layer.provide(database)),
      EventStore.layer.pipe(Layer.provide(database)),
      EffectOutbox.layer.pipe(Layer.provide(database)),
      ProviderReplayHarness.layerWithRegistry(
        { name: "capture-orch-delegate" },
        ProviderAdapterRegistry.layerFromAdapters([adapter]),
        { databaseLayer: database, runEffectWorker: false },
      ),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(CommandReceiptStore.layer.pipe(Layer.provide(database))),
  Layer.provideMerge(continuations),
);

const { CommandId, ThreadId, ProjectId, MessageId, EventId, NodeId } = contracts;
const model = { instanceId, model: "gpt-5.1-codex" };

const dispatch = (command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    yield* orchestrator.dispatch(command);
  });

const create = (threadId) =>
  dispatch({
    type: "thread.create",
    commandId: CommandId.make(`create:${threadId}`),
    threadId,
    projectId: ProjectId.make("project-1"),
    title: "Parent",
    modelSelection: model,
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    createdBy: "user",
    creationSource: "web",
  });

const send = (threadId, text, type = "start_immediately") =>
  dispatch({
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

const projectionOf = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    return yield* orchestrator.getThreadProjection(threadId);
  });

let applied = 0;
const apply = (threadId, type, payload, extra = {}) =>
  Effect.gen(function* () {
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const now = yield* DateTime.now;
    applied += 1;
    yield* projections.apply({
      id: EventId.make(`event:capture:${applied}`),
      type,
      threadId,
      occurredAt: now,
      payload,
      ...extra,
    });
  });

const patchRun = (threadId, patch, index = 0) =>
  Effect.gen(function* () {
    const run = (yield* projectionOf(threadId)).runs[index];
    yield* apply(threadId, "run.updated", { ...run, ...patch }, { runId: run.id });
    return run;
  });

const completeRun = (threadId, index = 0) =>
  Effect.gen(function* () {
    const now = yield* DateTime.now;
    return yield* patchRun(threadId, { status: "completed", startedAt: now, completedAt: now }, index);
  });

const patchTask = (threadId, taskId, patch) =>
  Effect.gen(function* () {
    const task = (yield* projectionOf(threadId)).subagents.find((row) => row.id === taskId);
    yield* apply(threadId, "subagent.updated", { ...task, ...patch }, { nodeId: task.id });
  });

const thread = (name) => ThreadId.make(`thread:${name}`);
const taskOf = (commandId) => NodeId.make(`node:delegated-task:${encodeURIComponent(commandId)}`);

/** A parent with one starting run: the run a task binds to. */
const started = (name) =>
  Effect.gen(function* () {
    yield* create(thread(name));
    yield* send(thread(name), "first");
    return (yield* projectionOf(thread(name))).runs[0];
  });

const request = (name, run, commandId, extra = {}) => ({
  type: "delegated_task.request",
  commandId: CommandId.make(commandId),
  parentThreadId: thread(name),
  parentRunId: run.id,
  parentNodeId: run.rootNodeId,
  task: "Survey the repository",
  modelSelection: model,
  runtimeMode: "full-access",
  interactionMode: "default",
  createdBy: "agent",
  creationSource: "mcp",
  ...extra,
});

const remoteRequest = (name, run, commandId, extra = {}) => ({
  type: "delegated_task.remote.request",
  commandId: CommandId.make(commandId),
  parentThreadId: thread(name),
  parentRunId: run.id,
  parentNodeId: run.rootNodeId,
  task: "Run the remote checks",
  driver: "codex",
  modelSelection: model,
  remoteChild: { environmentId: "env-remote", threadId: "thread:remote-child", label: "Laptop" },
  ...extra,
});

/** A parent run with one local task from `delegated_task.request`. */
const withTask = (name, extra = {}) =>
  Effect.gen(function* () {
    const run = yield* started(name);
    yield* dispatch(request(name, run, `task:${name}`, extra));
    return { run, taskId: taskOf(`task:${name}`) };
  });

/** A parent run with one remote task. */
const withRemoteTask = (name, extra = {}) =>
  Effect.gen(function* () {
    const run = yield* started(name);
    yield* dispatch(remoteRequest(name, run, `remote:${name}`, extra));
    return { run, taskId: taskOf(`remote:${name}`) };
  });

const finished = (status = "completed") =>
  Effect.gen(function* () {
    const now = yield* DateTime.now;
    return { status, result: `Task ${status}.`, completedAt: now };
  });

/** Drops the parent run's provider thread, so no wake reaches the continuation service. */
const withoutProviderThread = (name) => patchRun(thread(name), { providerThreadId: null });

const capture = (label, prepare, command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const eventStore = yield* EventStore.EventStoreV2;
    const sql = yield* SqlClient.SqlClient;
    const prepared = yield* prepare;
    const dispatched = command(prepared);
    const parent = dispatched.parentThreadId;
    const before = yield* Effect.option(projectionOf(parent));
    const afterSequence = yield* eventStore.latestSequence({});
    const queued = new Set(
      (yield* sql`SELECT effect_id FROM orchestration_v2_effect_outbox`).map((row) => row.effect_id),
    );
    offered.length = 0;
    const outcome = yield* Effect.exit(orchestrator.dispatch(dispatched));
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
      offered: offered.length,
      command: dispatched,
      before: before._tag === "Some" ? encodeProjection(before.value) : null,
      events: Array.from(events, ({ event }) => encodeEvent(event)),
      effects: effects.map((row) => ({ id: row.effect_id, request: JSON.parse(row.payload_json) })),
    };
  });

const cases = Effect.gen(function* () {
  return [
    // delegated_task.request: the parent's checks; the child it starts is not ported.
    yield* capture(
      "delegated_task.request starts a child thread",
      started("request"),
      (run) => request("request", run, "request-1", { completionWake: "always", title: "Survey" }),
    ),
    yield* capture(
      "delegated_task.request on a settled parent run is refused",
      Effect.gen(function* () {
        yield* started("request-settled");
        return yield* completeRun(thread("request-settled"));
      }),
      (run) => request("request-settled", run, "request-settled"),
    ),
    yield* capture(
      "delegated_task.request from a node outside the run is refused",
      started("request-node"),
      (run) => request("request-node", run, "request-node", { parentNodeId: "node:elsewhere" }),
    ),
    yield* capture(
      "delegated_task.request for an unknown provider instance is refused",
      started("request-adapter"),
      (run) =>
        request("request-adapter", run, "request-adapter", {
          modelSelection: { instanceId: "missing", model: "m" },
        }),
    ),
    yield* capture(
      "delegated_task.request on a missing parent is refused",
      Effect.void,
      () =>
        request("request-missing", { id: "run-missing", rootNodeId: "node-missing" }, "request-missing"),
    ),

    // delegated_task.remote.request
    yield* capture(
      "delegated_task.remote.request records a running remote task",
      started("remote"),
      (run) => remoteRequest("remote", run, "remote-1", { title: "Remote checks" }),
    ),
    yield* capture(
      "delegated_task.remote.request with a queued run there records a pending task",
      Effect.gen(function* () {
        const run = yield* started("remote-queued");
        yield* dispatch(request("remote-queued", run, "remote-queued-local"));
        return run;
      }),
      (run) =>
        remoteRequest("remote-queued", run, "remote-queued", {
          queued: true,
          completionWake: "always",
          task: `  ${"Long remote task ".repeat(6)}`.trim(),
        }),
    ),
    yield* capture(
      "delegated_task.remote.request on a settled parent run is refused",
      Effect.gen(function* () {
        yield* started("remote-settled");
        return yield* completeRun(thread("remote-settled"));
      }),
      (run) => remoteRequest("remote-settled", run, "remote-settled"),
    ),
    yield* capture(
      "delegated_task.remote.request following up a finished remote task binds to the last run",
      Effect.gen(function* () {
        const { run, taskId } = yield* withRemoteTask("remote-follow");
        yield* patchTask(thread("remote-follow"), taskId, yield* finished());
        return yield* completeRun(thread("remote-follow"));
      }),
      (run) => remoteRequest("remote-follow", run, "remote-follow-2"),
    ),
    yield* capture(
      "delegated_task.remote.request on a missing parent is refused",
      Effect.void,
      () => remoteRequest("remote-missing", { id: "run-missing", rootNodeId: "node" }, "remote-missing"),
    ),

    // delegated_task.remote.start
    yield* capture(
      "delegated_task.remote.start runs a pending remote task",
      withRemoteTask("start", { queued: true }),
      ({ taskId }) => ({
        type: "delegated_task.remote.start",
        commandId: CommandId.make("start-1"),
        parentThreadId: thread("start"),
        taskId,
      }),
    ),
    yield* capture(
      "delegated_task.remote.start of a running task is refused",
      withRemoteTask("start-running"),
      ({ taskId }) => ({
        type: "delegated_task.remote.start",
        commandId: CommandId.make("start-running"),
        parentThreadId: thread("start-running"),
        taskId,
      }),
    ),

    // delegated_task.remote.stop
    yield* capture(
      "delegated_task.remote.stop owes a stop to a finished remote task",
      Effect.gen(function* () {
        const prepared = yield* withRemoteTask("stop");
        yield* patchTask(thread("stop"), prepared.taskId, {
          ...(yield* finished()),
          remoteChild: {
            environmentId: "env-remote",
            threadId: "thread:remote-child",
            label: "Laptop",
            stopCount: 2,
          },
        });
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.remote.stop",
        commandId: CommandId.make("stop-1"),
        parentThreadId: thread("stop"),
        taskId,
      }),
    ),
    yield* capture(
      "delegated_task.remote.stop of an unfinished task is refused",
      withRemoteTask("stop-running"),
      ({ taskId }) => ({
        type: "delegated_task.remote.stop",
        commandId: CommandId.make("stop-running"),
        parentThreadId: thread("stop-running"),
        taskId,
      }),
    ),

    // delegated_task.remote.complete
    yield* capture(
      "delegated_task.remote.complete during the spawning run waits for it",
      withRemoteTask("complete"),
      ({ taskId }) => ({
        type: "delegated_task.remote.complete",
        commandId: CommandId.make("complete-1"),
        parentThreadId: thread("complete"),
        taskId,
        status: "completed",
        result: "All checks pass.",
        executedModel: "gpt-5.1-codex-mini",
        stoppedThere: "ran-out",
      }),
    ),
    yield* capture(
      "delegated_task.remote.complete that always wakes claims a delivery",
      Effect.gen(function* () {
        const prepared = yield* withRemoteTask("complete-wake", { completionWake: "always" });
        yield* withoutProviderThread("complete-wake");
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.remote.complete",
        commandId: CommandId.make("complete-wake"),
        parentThreadId: thread("complete-wake"),
        taskId,
        status: "failed",
        result: "The checks failed.",
      }),
    ),
    yield* capture(
      "delegated_task.remote.complete after the parent run ends offers the wake",
      Effect.gen(function* () {
        const prepared = yield* withRemoteTask("complete-offer");
        yield* completeRun(thread("complete-offer"));
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.remote.complete",
        commandId: CommandId.make("complete-offer"),
        parentThreadId: thread("complete-offer"),
        taskId,
        status: "completed",
        result: "Done there.",
      }),
    ),
    yield* capture(
      "delegated_task.remote.complete of a finished task owes a stop",
      Effect.gen(function* () {
        const prepared = yield* withRemoteTask("complete-owed");
        yield* patchTask(thread("complete-owed"), prepared.taskId, yield* finished("cancelled"));
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.remote.complete",
        commandId: CommandId.make("complete-owed"),
        parentThreadId: thread("complete-owed"),
        taskId,
        status: "completed",
        result: "Late result.",
      }),
    ),
    yield* capture(
      "delegated_task.remote.complete records the owed stop reaching it",
      Effect.gen(function* () {
        const prepared = yield* withRemoteTask("complete-stopped");
        yield* patchTask(thread("complete-stopped"), prepared.taskId, {
          ...(yield* finished("cancelled")),
          remoteChild: {
            environmentId: "env-remote",
            threadId: "thread:remote-child",
            label: "Laptop",
            stoppedThere: false,
            stopCount: 1,
          },
        });
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.remote.complete",
        commandId: CommandId.make("complete-stopped"),
        parentThreadId: thread("complete-stopped"),
        taskId,
        status: "cancelled",
        result: "Stopped.",
        stoppedThere: "stopped",
        stopCount: 1,
      }),
    ),
    yield* capture(
      "delegated_task.remote.complete for an earlier stop records nothing",
      Effect.gen(function* () {
        const prepared = yield* withRemoteTask("complete-stale");
        yield* patchTask(thread("complete-stale"), prepared.taskId, {
          ...(yield* finished("cancelled")),
          remoteChild: {
            environmentId: "env-remote",
            threadId: "thread:remote-child",
            label: "Laptop",
            stoppedThere: false,
            stopCount: 2,
          },
        });
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.remote.complete",
        commandId: CommandId.make("complete-stale"),
        parentThreadId: thread("complete-stale"),
        taskId,
        status: "cancelled",
        result: "Stopped.",
        stoppedThere: "stopped",
        stopCount: 1,
      }),
    ),
    yield* capture(
      "delegated_task.remote.complete of a local task is refused",
      withTask("complete-local"),
      ({ taskId }) => ({
        type: "delegated_task.remote.complete",
        commandId: CommandId.make("complete-local"),
        parentThreadId: thread("complete-local"),
        taskId,
        status: "completed",
        result: "Done.",
      }),
    ),

    // delegated_task.wake-policy
    yield* capture(
      "delegated_task.wake-policy changes a running task's wake",
      withTask("wake", { completionWake: "always" }),
      ({ taskId }) => ({
        type: "delegated_task.wake-policy",
        commandId: CommandId.make("wake-1"),
        parentThreadId: thread("wake"),
        taskId,
        completionWake: "settled_only",
      }),
    ),
    yield* capture(
      "delegated_task.wake-policy to the same wake is refused",
      withTask("wake-same", { completionWake: "always" }),
      ({ taskId }) => ({
        type: "delegated_task.wake-policy",
        commandId: CommandId.make("wake-same"),
        parentThreadId: thread("wake-same"),
        taskId,
        completionWake: "always",
      }),
    ),
    yield* capture(
      "delegated_task.wake-policy for an unknown task is refused",
      started("wake-unknown"),
      () => ({
        type: "delegated_task.wake-policy",
        commandId: CommandId.make("wake-unknown"),
        parentThreadId: thread("wake-unknown"),
        taskId: NodeId.make("node:unknown"),
        completionWake: "always",
      }),
    ),
    yield* capture(
      "delegated_task.wake-policy always on a finished task claims a delivery",
      Effect.gen(function* () {
        const prepared = yield* withTask("wake-claim");
        yield* patchTask(thread("wake-claim"), prepared.taskId, {
          ...(yield* finished()),
          completionDelivery: { state: "pending", observedByRunId: null },
        });
        yield* withoutProviderThread("wake-claim");
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.wake-policy",
        commandId: CommandId.make("wake-claim"),
        parentThreadId: thread("wake-claim"),
        taskId,
        completionWake: "always",
      }),
    ),
    yield* capture(
      "delegated_task.wake-policy always on a finished task offers the wake",
      Effect.gen(function* () {
        const prepared = yield* withTask("wake-offer");
        yield* patchTask(thread("wake-offer"), prepared.taskId, {
          ...(yield* finished()),
          completionDelivery: { state: "pending", observedByRunId: null },
        });
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.wake-policy",
        commandId: CommandId.make("wake-offer"),
        parentThreadId: thread("wake-offer"),
        taskId,
        completionWake: "always",
      }),
    ),
    yield* capture(
      "delegated_task.wake-policy after the parent run ended plans nothing more",
      Effect.gen(function* () {
        const prepared = yield* withTask("wake-ended");
        yield* patchTask(thread("wake-ended"), prepared.taskId, yield* finished());
        yield* completeRun(thread("wake-ended"));
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.wake-policy",
        commandId: CommandId.make("wake-ended"),
        parentThreadId: thread("wake-ended"),
        taskId,
        completionWake: "always",
      }),
    ),

    // delegated_task.completion-delivery.acknowledge and .dispose
    yield* capture(
      "delegated_task.completion-delivery.acknowledge records the observing run",
      withTask("ack"),
      ({ run, taskId }) => ({
        type: "delegated_task.completion-delivery.acknowledge",
        commandId: CommandId.make("ack-1"),
        parentThreadId: thread("ack"),
        taskId,
        observedByRunId: run.id,
      }),
    ),
    yield* capture(
      "delegated_task.completion-delivery.dispose disposes the result",
      withTask("dispose"),
      ({ taskId }) => ({
        type: "delegated_task.completion-delivery.dispose",
        commandId: CommandId.make("dispose-1"),
        parentThreadId: thread("dispose"),
        taskId,
      }),
    ),
    yield* capture(
      "delegated_task.completion-delivery.acknowledge of a disposed task re-emits it",
      Effect.gen(function* () {
        const prepared = yield* withTask("ack-disposed");
        yield* patchTask(thread("ack-disposed"), prepared.taskId, {
          completionDelivery: { state: "disposed", observedByRunId: null },
        });
        return prepared;
      }),
      ({ run, taskId }) => ({
        type: "delegated_task.completion-delivery.acknowledge",
        commandId: CommandId.make("ack-disposed"),
        parentThreadId: thread("ack-disposed"),
        taskId,
        observedByRunId: run.id,
      }),
    ),
    yield* capture(
      "delegated_task.completion-delivery.dispose of an unknown task is refused",
      started("dispose-unknown"),
      () => ({
        type: "delegated_task.completion-delivery.dispose",
        commandId: CommandId.make("dispose-unknown"),
        parentThreadId: thread("dispose-unknown"),
        taskId: NodeId.make("node:unknown"),
      }),
    ),
    yield* capture(
      "delegated_task.completion-delivery.acknowledge unobserved of a running task records nothing",
      withTask("ack-unobserved"),
      ({ taskId }) => ({
        type: "delegated_task.completion-delivery.acknowledge",
        commandId: CommandId.make("ack-unobserved"),
        parentThreadId: thread("ack-unobserved"),
        taskId,
        observedByRunId: null,
      }),
    ),
    yield* capture(
      "delegated_task.completion-delivery.acknowledge unobserved after the run ended claims a delivery",
      Effect.gen(function* () {
        const prepared = yield* withTask("ack-late");
        yield* patchTask(thread("ack-late"), prepared.taskId, {
          ...(yield* finished()),
          completionDelivery: { state: "pending", observedByRunId: null },
        });
        yield* completeRun(thread("ack-late"));
        yield* withoutProviderThread("ack-late");
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.completion-delivery.acknowledge",
        commandId: CommandId.make("ack-late"),
        parentThreadId: thread("ack-late"),
        taskId,
        observedByRunId: null,
      }),
    ),
    yield* capture(
      "delegated_task.completion-delivery.dispose of the last task cancels its queued wake",
      Effect.gen(function* () {
        const prepared = yield* withTask("dispose-wake");
        yield* send(thread("dispose-wake"), "wake", "queue_after_active");
        const messageId = MessageId.make(`message:${thread("dispose-wake")}:wake`);
        yield* patchRun(thread("dispose-wake"), {
          delegatedCompletion: {
            disposition: "open",
            nextGeneration: 2,
            delivery: { generation: 1, messageId, taskIds: [prepared.taskId] },
          },
        });
        yield* patchTask(thread("dispose-wake"), prepared.taskId, {
          ...(yield* finished()),
          completionDelivery: { state: "claimed", observedByRunId: null },
        });
        return prepared;
      }),
      ({ taskId }) => ({
        type: "delegated_task.completion-delivery.dispose",
        commandId: CommandId.make("dispose-wake"),
        parentThreadId: thread("dispose-wake"),
        taskId,
      }),
    ),
    yield* capture(
      "delegated_task.completion-delivery.acknowledge of one task rewrites the queued wake",
      Effect.gen(function* () {
        const first = yield* withTask("ack-wake");
        yield* dispatch(request("ack-wake", first.run, "task:ack-wake-2", { title: "Second" }));
        const second = taskOf("task:ack-wake-2");
        yield* send(thread("ack-wake"), "wake", "queue_after_active");
        const messageId = MessageId.make(`message:${thread("ack-wake")}:wake`);
        yield* patchRun(thread("ack-wake"), {
          delegatedCompletion: {
            disposition: "open",
            nextGeneration: 2,
            delivery: { generation: 1, messageId, taskIds: [first.taskId, second] },
          },
        });
        for (const taskId of [first.taskId, second]) {
          yield* patchTask(thread("ack-wake"), taskId, {
            ...(yield* finished()),
            completionDelivery: { state: "claimed", observedByRunId: null },
          });
        }
        return first;
      }),
      ({ run, taskId }) => ({
        type: "delegated_task.completion-delivery.acknowledge",
        commandId: CommandId.make("ack-wake"),
        parentThreadId: thread("ack-wake"),
        taskId,
        observedByRunId: run.id,
      }),
    ),
  ];
});

const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
if (out === undefined) console.log(JSON.stringify(captured, null, 2));
else writeFileSync(resolve(out), `${JSON.stringify(captured, null, 2)}\n`);
