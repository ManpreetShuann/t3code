// Capture the card-record and handoff plans from the original orchestrator, so
// `tests/orch_records.rs` compares against what it really emits.
//
// Same layer as `capture-orch-delegate.mjs`. Each case builds its threads
// through the original `OrchestratorV2`, shapes runs and threads with
// projection updates where no command reaches that state without a provider,
// records the projection of the thread the command keys on (and of
// `thread.created.record`'s target), dispatches one of `thread.created.record`,
// `secret_request.record`, `feedback_request.record`,
// `handoff_request.record`, `link_request.record` or `thread.handoff.update`,
// and writes the events it stored (including any a post-commit step wrote) and
// the effects it queued, or the refusal's tag and the detail
// `userFacingDispatchErrorMessage` reports. Run from the original checkout's
// `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-records.mjs \
//     native/rust-rewrite/server/fixtures/orch-records-capture.json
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

const continuations = Layer.succeed(ProviderContinuationRequests.ProviderContinuationRequests, {
  offer: () => Effect.void,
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
        { name: "capture-orch-records" },
        ProviderAdapterRegistry.layerFromAdapters([adapter]),
        { databaseLayer: database, runEffectWorker: false },
      ),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(CommandReceiptStore.layer.pipe(Layer.provide(database))),
  Layer.provideMerge(continuations),
);

const { CommandId, ThreadId, ProjectId, MessageId, EventId, TurnItemId } = contracts;
const model = { instanceId, model: "gpt-5.1-codex" };

const dispatch = (command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    yield* orchestrator.dispatch(command);
  });

const thread = (name) => ThreadId.make(`thread:${name}`);

const create = (name, project = "project-1", title = "Parent") =>
  dispatch({
    type: "thread.create",
    commandId: CommandId.make(`create:${name}`),
    threadId: thread(name),
    projectId: ProjectId.make(project),
    title,
    modelSelection: model,
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    createdBy: "user",
    creationSource: "web",
  });

const send = (name, text, type = "start_immediately") =>
  dispatch({
    type: "message.dispatch",
    commandId: CommandId.make(`send:${name}:${text}`),
    threadId: thread(name),
    messageId: MessageId.make(`message:${name}:${text}`),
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

const patchRun = (name, patch, index = 0) =>
  Effect.gen(function* () {
    const run = (yield* projectionOf(thread(name))).runs[index];
    yield* apply(thread(name), "run.updated", { ...run, ...patch }, { runId: run.id });
    return run;
  });

const completeRun = (name, index = 0) =>
  Effect.gen(function* () {
    const now = yield* DateTime.now;
    return yield* patchRun(name, { status: "completed", startedAt: now, completedAt: now }, index);
  });

const patchThread = (name, patch) =>
  Effect.gen(function* () {
    const row = (yield* projectionOf(thread(name))).thread;
    yield* apply(thread(name), "thread.metadata-updated", { ...row, ...patch });
  });

const at = (iso) => DateTime.makeUnsafe(iso);
const snooze = (name) => patchThread(name, { snoozedUntil: at("2027-01-01T00:00:00.000Z"), snoozedAt: at("2026-12-01T00:00:00.000Z") });

/** A thread with one starting run: the run a card binds to. */
const started = (name, project = "project-1") =>
  Effect.gen(function* () {
    yield* create(name, project);
    yield* send(name, "first");
    return (yield* projectionOf(thread(name))).runs[0];
  });

/** A thread whose first run is active and whose second waits behind it. */
const twoRuns = (name) =>
  Effect.gen(function* () {
    yield* started(name);
    yield* send(name, "second", "queue_after_active");
    return (yield* projectionOf(thread(name))).runs;
  });

let commands = 0;
const id = (label) => CommandId.make(`${label}:${(commands += 1)}`);

const secret = (name, run, turnItemId, secretStatus, extra = {}) => ({
  type: "secret_request.record",
  commandId: id(`secret:${name}`),
  threadId: thread(name),
  runId: run.id,
  nodeId: run.rootNodeId,
  turnItemId: TurnItemId.make(turnItemId),
  label: "API key",
  reason: "To call the service",
  secretStatus,
  ...extra,
});

const preview = {
  kind: "bug",
  subject: "Tool output cut",
  expected: "All of it",
  actual: "Half",
  workaround: "None",
  trace: null,
};
const trace = { turns: 2, textTurns: 1, truncated: false, entries: [] };

const feedback = (name, run, turnItemId, feedbackStatus, extra = {}) => ({
  type: "feedback_request.record",
  commandId: id(`feedback:${name}`),
  threadId: thread(name),
  runId: run.id,
  nodeId: run.rootNodeId,
  turnItemId: TurnItemId.make(turnItemId),
  preview,
  feedbackStatus,
  ...extra,
});

const moveRequest = (name, run, turnItemId, handoffStatus, extra = {}) => ({
  type: "handoff_request.record",
  commandId: id(`handoff-request:${name}`),
  threadId: thread(name),
  runId: run.id,
  nodeId: run.rootNodeId,
  turnItemId: TurnItemId.make(turnItemId),
  handoffStatus,
  ...extra,
});

const link = (name, run, turnItemId, linkStatus, extra = {}) => ({
  type: "link_request.record",
  commandId: id(`link:${name}`),
  threadId: thread(name),
  runId: run.id,
  nodeId: run.rootNodeId,
  turnItemId: TurnItemId.make(turnItemId),
  reason: "To run the tests there",
  linkStatus,
  ...extra,
});

const pendingMove = { state: "pending", handoffId: "handoff-1", environmentId: "env-remote", label: "Laptop" };
const departingMove = { ...pendingMove, state: "departing" };
const failedMove = { state: "failed", handoffId: "handoff-1", environmentId: "env-remote", label: "Laptop", lastError: "Lost" };

const handoffUpdate = (name, expected, handoff, extra = {}) => ({
  type: "thread.handoff.update",
  commandId: id(`handoff:${name}`),
  threadId: thread(name),
  expected,
  handoff,
  ...extra,
});

const createdRecord = (name, run, target, targetRunId, extra = {}) => ({
  type: "thread.created.record",
  commandId: id(`created:${name}`),
  parentThreadId: thread(name),
  parentRunId: run.id,
  parentNodeId: run.rootNodeId,
  targetThreadId: thread(target),
  targetRunId,
  ...extra,
});

const capture = (label, prepare, command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const eventStore = yield* EventStore.EventStoreV2;
    const sql = yield* SqlClient.SqlClient;
    const prepared = yield* prepare;
    const dispatched = command(prepared);
    const keyed = dispatched.parentThreadId ?? dispatched.threadId;
    const before = yield* Effect.option(projectionOf(keyed));
    const target =
      dispatched.targetThreadId === undefined
        ? undefined
        : yield* Effect.option(projectionOf(dispatched.targetThreadId));
    const afterSequence = yield* eventStore.latestSequence({});
    const queued = new Set(
      (yield* sql`SELECT effect_id FROM orchestration_v2_effect_outbox`).map((row) => row.effect_id),
    );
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
      command: dispatched,
      before: before._tag === "Some" ? encodeProjection(before.value) : null,
      ...(target === undefined
        ? {}
        : { target: target._tag === "Some" ? encodeProjection(target.value) : null }),
      events: Array.from(events, ({ event }) => encodeEvent(event)),
      effects: effects.map((row) => ({ id: row.effect_id, request: JSON.parse(row.payload_json) })),
    };
  });

/** Records a pending card first, as the agent's ask does, and returns the run. */
const withCard = (name, ask) =>
  Effect.gen(function* () {
    const run = yield* started(name);
    yield* dispatch(ask(run));
    return run;
  });

const cases = Effect.gen(function* () {
  return [
    // thread.created.record
    yield* capture(
      "thread.created.record names the target's latest run",
      Effect.gen(function* () {
        const run = yield* started("created");
        const targetRun = yield* started("created-target");
        return { run, targetRun };
      }),
      ({ run, targetRun }) => createdRecord("created", run, "created-target", targetRun.id),
    ),
    yield* capture(
      "thread.created.record without a target run",
      Effect.gen(function* () {
        const run = yield* started("created-idle");
        yield* create("created-idle-target", "project-1", "Child title");
        return run;
      }),
      (run) => createdRecord("created-idle", run, "created-idle-target", null),
    ),
    yield* capture(
      "thread.created.record after earlier items numbers past them",
      Effect.gen(function* () {
        const run = yield* withCard("created-late", (run) => secret("created-late", run, "secret-early", "pending"));
        yield* create("created-late-target");
        return run;
      }),
      (run) => createdRecord("created-late", run, "created-late-target", null),
    ),
    yield* capture(
      "thread.created.record from a node outside the run is refused",
      Effect.gen(function* () {
        const run = yield* started("created-node");
        yield* create("created-node-target");
        return run;
      }),
      (run) => createdRecord("created-node", run, "created-node-target", null, { parentNodeId: "node:elsewhere" }),
    ),
    yield* capture(
      "thread.created.record for an unknown parent run is refused",
      Effect.gen(function* () {
        const run = yield* started("created-run");
        yield* create("created-run-target");
        return run;
      }),
      (run) => createdRecord("created-run", run, "created-run-target", null, { parentRunId: "run:missing" }),
    ),
    yield* capture(
      "thread.created.record for a target in another project is refused",
      Effect.gen(function* () {
        const run = yield* started("created-project");
        yield* create("created-project-target", "project-2");
        return run;
      }),
      (run) => createdRecord("created-project", run, "created-project-target", null),
    ),
    yield* capture(
      "thread.created.record naming another thread's run is refused",
      Effect.gen(function* () {
        const run = yield* started("created-foreign");
        yield* create("created-foreign-target");
        return run;
      }),
      (run) => createdRecord("created-foreign", run, "created-foreign-target", run.id),
    ),
    yield* capture(
      "thread.created.record for a missing target is refused",
      started("created-missing"),
      (run) => createdRecord("created-missing", run, "created-missing-target", null),
    ),
    yield* capture(
      "thread.created.record on a missing parent is refused",
      Effect.void,
      () => ({
        type: "thread.created.record",
        commandId: id("created:absent"),
        parentThreadId: thread("created-absent"),
        parentRunId: "run:absent",
        parentNodeId: "node:absent",
        targetThreadId: thread("created-absent-target"),
        targetRunId: null,
      }),
    ),

    // secret_request.record
    yield* capture(
      "secret_request.record asks with every optional field",
      started("secret-new"),
      (run) =>
        secret("secret-new", run, "secret-1", "pending", {
          url: "https://example.com/keys",
          placeholder: "sk-...",
          delivery: "file",
          fields: [{ name: "token", label: "Token", secret: true }],
        }),
    ),
    yield* capture(
      "secret_request.record saved on a snoozed thread unsnoozes it",
      Effect.gen(function* () {
        const run = yield* withCard("secret-saved", (run) => secret("secret-saved", run, "secret-1", "pending"));
        yield* snooze("secret-saved");
        return run;
      }),
      (run) => secret("secret-saved", run, "secret-1", "saved"),
    ),
    yield* capture(
      "secret_request.record declined after a steer keeps the card's node",
      Effect.gen(function* () {
        const run = yield* withCard("secret-steer", (run) => secret("secret-steer", run, "secret-1", "pending"));
        yield* patchRun("secret-steer", { rootNodeId: "node:steered" });
        return run;
      }),
      (run) => secret("secret-steer", run, "secret-1", "declined", { nodeId: "node:steered" }),
    ),
    yield* capture(
      "secret_request.record on an answered card records it unchanged",
      Effect.gen(function* () {
        const run = yield* withCard("secret-again", (run) => secret("secret-again", run, "secret-1", "pending"));
        yield* dispatch(secret("secret-again", run, "secret-1", "saved"));
        return run;
      }),
      (run) => secret("secret-again", run, "secret-1", "cancelled"),
    ),
    yield* capture(
      "secret_request.record repeating a pending ask records it unchanged",
      withCard("secret-repeat", (run) => secret("secret-repeat", run, "secret-1", "pending")),
      (run) => secret("secret-repeat", run, "secret-1", "pending", { label: "Other" }),
    ),
    yield* capture(
      "secret_request.record for an unknown run is refused",
      started("secret-run"),
      (run) => secret("secret-run", run, "secret-1", "pending", { runId: "run:missing" }),
    ),
    yield* capture(
      "secret_request.record from a node outside the run is refused",
      started("secret-node"),
      (run) => secret("secret-node", run, "secret-1", "pending", { nodeId: "node:elsewhere" }),
    ),
    yield* capture(
      "secret_request.record for another run's card is refused",
      Effect.gen(function* () {
        const runs = yield* twoRuns("secret-other");
        yield* dispatch(secret("secret-other", runs[0], "secret-1", "pending"));
        return runs[1];
      }),
      (run) => secret("secret-other", run, "secret-1", "saved"),
    ),
    yield* capture(
      "secret_request.record on a missing thread is refused",
      Effect.void,
      () => secret("secret-absent", { id: "run:absent", rootNodeId: "node:absent" }, "secret-1", "pending"),
    ),

    // feedback_request.record
    yield* capture(
      "feedback_request.record asks with a trace",
      started("feedback-new"),
      (run) => feedback("feedback-new", run, "feedback-1", "pending", { conversationTrace: trace }),
    ),
    yield* capture(
      "feedback_request.record sent drops the unsent trace",
      withCard("feedback-sent", (run) =>
        feedback("feedback-sent", run, "feedback-1", "pending", { conversationTrace: trace }),
      ),
      (run) => feedback("feedback-sent", run, "feedback-1", "sent"),
    ),
    yield* capture(
      "feedback_request.record declined after a steer keeps the card's node",
      Effect.gen(function* () {
        const run = yield* withCard("feedback-steer", (run) => feedback("feedback-steer", run, "feedback-1", "pending"));
        yield* patchRun("feedback-steer", { rootNodeId: "node:steered" });
        return run;
      }),
      (run) => feedback("feedback-steer", run, "feedback-1", "declined", { nodeId: "node:steered" }),
    ),
    yield* capture(
      "feedback_request.record on a decided card records nothing",
      Effect.gen(function* () {
        const run = yield* withCard("feedback-decided", (run) => feedback("feedback-decided", run, "feedback-1", "pending"));
        yield* dispatch(feedback("feedback-decided", run, "feedback-1", "declined"));
        return run;
      }),
      (run) => feedback("feedback-decided", run, "feedback-1", "sent"),
    ),
    yield* capture(
      "feedback_request.record repeating a pending ask records nothing",
      withCard("feedback-repeat", (run) => feedback("feedback-repeat", run, "feedback-1", "pending")),
      (run) => feedback("feedback-repeat", run, "feedback-1", "pending"),
    ),
    yield* capture(
      "feedback_request.record for an unknown run is refused",
      started("feedback-run"),
      (run) => feedback("feedback-run", run, "feedback-1", "pending", { runId: "run:missing" }),
    ),
    yield* capture(
      "feedback_request.record from a node outside the run is refused",
      started("feedback-node"),
      (run) => feedback("feedback-node", run, "feedback-1", "pending", { nodeId: "node:elsewhere" }),
    ),
    yield* capture(
      "feedback_request.record for another run's card is refused",
      Effect.gen(function* () {
        const runs = yield* twoRuns("feedback-other");
        yield* dispatch(feedback("feedback-other", runs[0], "feedback-1", "pending"));
        return runs[1];
      }),
      (run) => feedback("feedback-other", run, "feedback-1", "sent"),
    ),

    // handoff_request.record
    yield* capture(
      "handoff_request.record asks with every optional field",
      started("move-new"),
      (run) =>
        moveRequest("move-new", run, "move-1", "pending", {
          environmentId: "env-remote",
          label: "Laptop",
          projectId: "project-remote",
          continuationPrompt: "Carry on there",
        }),
    ),
    yield* capture(
      "handoff_request.record accepted names where it went",
      withCard("move-accepted", (run) =>
        moveRequest("move-accepted", run, "move-1", "pending", { environmentId: "env-remote" }),
      ),
      (run) =>
        moveRequest("move-accepted", run, "move-1", "accepted", {
          acceptedEnvironmentId: "env-other",
          acceptedLabel: "Desktop",
        }),
    ),
    yield* capture(
      "handoff_request.record declining an answered card is refused",
      Effect.gen(function* () {
        const run = yield* withCard("move-declined", (run) => moveRequest("move-declined", run, "move-1", "pending"));
        yield* dispatch(moveRequest("move-declined", run, "move-1", "cancelled"));
        return run;
      }),
      (run) => moveRequest("move-declined", run, "move-1", "declined"),
    ),
    yield* capture(
      "handoff_request.record closing an answered card records nothing",
      Effect.gen(function* () {
        const run = yield* withCard("move-closed", (run) => moveRequest("move-closed", run, "move-1", "pending"));
        yield* dispatch(moveRequest("move-closed", run, "move-1", "declined"));
        return run;
      }),
      (run) => moveRequest("move-closed", run, "move-1", "cancelled"),
    ),
    yield* capture(
      "handoff_request.record repeating a pending ask records nothing",
      withCard("move-repeat", (run) => moveRequest("move-repeat", run, "move-1", "pending")),
      (run) => moveRequest("move-repeat", run, "move-1", "pending"),
    ),
    yield* capture(
      "handoff_request.record for an unknown run is refused",
      started("move-run"),
      (run) => moveRequest("move-run", run, "move-1", "pending", { runId: "run:missing" }),
    ),
    yield* capture(
      "handoff_request.record from a node outside the run is refused",
      started("move-node"),
      (run) => moveRequest("move-node", run, "move-1", "pending", { nodeId: "node:elsewhere" }),
    ),
    yield* capture(
      "handoff_request.record for another run's card is refused",
      Effect.gen(function* () {
        const runs = yield* twoRuns("move-other");
        yield* dispatch(moveRequest("move-other", runs[0], "move-1", "pending"));
        return runs[1];
      }),
      (run) => moveRequest("move-other", run, "move-1", "accepted"),
    ),

    // link_request.record
    yield* capture(
      "link_request.record asks with every optional field",
      started("link-new"),
      (run) =>
        link("link-new", run, "link-1", "pending", {
          url: "https://laptop.example",
          environmentId: "env-a",
          label: "Laptop",
          hint: "laptop",
          requestedAccess: "full-access",
        }),
    ),
    yield* capture(
      "link_request.record titles a card by its url",
      started("link-url"),
      (run) => link("link-url", run, "link-1", "pending", { url: "https://laptop.example" }),
    ),
    yield* capture(
      "link_request.record linked closes older cards for the same machine and unsnoozes",
      Effect.gen(function* () {
        const run = yield* started("link-linked");
        const ask = (turnItemId, extra) =>
          dispatch(link("link-linked", run, turnItemId, "pending", { requestedAccess: "full-access", ...extra }));
        yield* ask("link-old", { environmentId: "env-a" });
        yield* ask("link-answering", { environmentId: "env-a" });
        yield* ask("link-elsewhere", { environmentId: "env-b" });
        yield* ask("link-hint", { hint: " Laptop " });
        yield* ask("link-new", { environmentId: "env-a" });
        yield* snooze("link-linked");
        return run;
      }),
      (run) =>
        link("link-linked", run, "link-new", "linked", {
          environmentId: "env-a",
          requestedAccess: "full-access",
          linkedEnvironmentId: "env-a",
          linkedLabel: "laptop",
          linkedAccess: "full-access",
          answeringTurnItemIds: ["link-answering"],
        }),
    ),
    yield* capture(
      "link_request.record failed ends the card as failed",
      withCard("link-failed", (run) => link("link-failed", run, "link-1", "pending")),
      (run) => link("link-failed", run, "link-1", "failed", { failure: "Pairing code expired" }),
    ),
    yield* capture(
      "link_request.record answered after the run settled keeps its card",
      Effect.gen(function* () {
        const run = yield* withCard("link-late", (run) => link("link-late", run, "link-1", "pending"));
        yield* completeRun("link-late");
        yield* patchRun("link-late", { rootNodeId: "node:steered" });
        return run;
      }),
      (run) => link("link-late", run, "link-1", "declined", { nodeId: "node:steered" }),
    ),
    yield* capture(
      "link_request.record on an answered card records it unchanged",
      Effect.gen(function* () {
        const run = yield* withCard("link-again", (run) => link("link-again", run, "link-1", "pending"));
        yield* dispatch(link("link-again", run, "link-1", "declined"));
        return run;
      }),
      (run) =>
        link("link-again", run, "link-1", "linked", {
          linkedEnvironmentId: "env-a",
          wake: {
            messageId: "message:link-again:wake",
            text: "Linked",
            notification: { source: { kind: "system" }, outcome: "completed", summary: "Linked" },
          },
        }),
    ),
    yield* capture(
      "link_request.record with a wake tells the agent",
      withCard("link-wake", (run) => link("link-wake", run, "link-1", "pending")),
      (run) =>
        link("link-wake", run, "link-1", "declined", {
          wake: {
            messageId: "message:link-wake:wake",
            text: "The user declined.",
            notification: { source: { kind: "system" }, outcome: "cancelled", summary: "Declined" },
          },
        }),
    ),
    yield* capture(
      "link_request.record with a wake on an archived thread wakes nobody",
      Effect.gen(function* () {
        const run = yield* withCard("link-archived", (run) => link("link-archived", run, "link-1", "pending"));
        yield* patchThread("link-archived", { archivedAt: at("2026-12-01T00:00:00.000Z") });
        return run;
      }),
      (run) =>
        link("link-archived", run, "link-1", "declined", {
          wake: {
            messageId: "message:link-archived:wake",
            text: "The user declined.",
            notification: { source: { kind: "system" }, outcome: "cancelled", summary: "Declined" },
          },
        }),
    ),
    yield* capture(
      "link_request.record asking on a settled run is refused",
      Effect.gen(function* () {
        yield* started("link-settled");
        return yield* completeRun("link-settled");
      }),
      (run) => link("link-settled", run, "link-1", "pending"),
    ),
    yield* capture(
      "link_request.record asking on a stopping run is refused",
      Effect.gen(function* () {
        const run = yield* started("link-stopping");
        yield* apply(
          thread("link-stopping"),
          "turn-item.updated",
          {
            id: "turn-item:stop",
            threadId: thread("link-stopping"),
            runId: run.id,
            nodeId: run.rootNodeId,
            providerThreadId: null,
            providerTurnId: null,
            nativeItemRef: null,
            parentItemId: null,
            ordinal: 50,
            status: "pending",
            title: "Stop",
            startedAt: at("2026-12-01T00:00:00.000Z"),
            completedAt: null,
            updatedAt: at("2026-12-01T00:00:00.000Z"),
            type: "run_interrupt_request",
            message: "Stop",
          },
          { runId: run.id, nodeId: run.rootNodeId },
        );
        return run;
      }),
      (run) => link("link-stopping", run, "link-1", "pending"),
    ),
    yield* capture(
      "link_request.record for an unknown run is refused",
      started("link-run"),
      (run) => link("link-run", run, "link-1", "pending", { runId: "run:missing" }),
    ),
    yield* capture(
      "link_request.record from a node outside the run is refused",
      started("link-node"),
      (run) => link("link-node", run, "link-1", "pending", { nodeId: "node:elsewhere" }),
    ),
    yield* capture(
      "link_request.record for another run's card is refused",
      Effect.gen(function* () {
        const runs = yield* twoRuns("link-other");
        yield* dispatch(link("link-other", runs[0], "link-1", "pending"));
        return runs[1];
      }),
      (run) => link("link-other", run, "link-1", "declined"),
    ),

    // thread.handoff.update
    yield* capture(
      "thread.handoff.update starts a move",
      started("handoff-start"),
      () => handoffUpdate("handoff-start", null, pendingMove),
    ),
    yield* capture(
      "thread.handoff.update accepting a move request answers its card",
      withCard("handoff-accept", (run) =>
        moveRequest("handoff-accept", run, "move-1", "pending", { environmentId: "env-remote" }),
      ),
      () => handoffUpdate("handoff-accept", null, pendingMove, { acceptRequestId: "move-1" }),
    ),
    yield* capture(
      "thread.handoff.update departs a settled thread and answers its card",
      Effect.gen(function* () {
        const run = yield* withCard("handoff-depart", (run) => moveRequest("handoff-depart", run, "move-1", "pending"));
        yield* completeRun("handoff-depart");
        yield* patchThread("handoff-depart", { handoff: pendingMove });
        return run;
      }),
      () => handoffUpdate("handoff-depart", "pending", departingMove, { acceptRequestId: "move-1" }),
    ),
    yield* capture(
      "thread.handoff.update departing while a turn runs is refused",
      Effect.gen(function* () {
        yield* started("handoff-busy");
        yield* patchThread("handoff-busy", { handoff: pendingMove });
      }),
      () => handoffUpdate("handoff-busy", "pending", departingMove),
    ),
    yield* capture(
      "thread.handoff.update departing while a turn waits is refused",
      Effect.gen(function* () {
        yield* twoRuns("handoff-queued");
        yield* completeRun("handoff-queued");
        yield* patchThread("handoff-queued", { handoff: pendingMove });
      }),
      () => handoffUpdate("handoff-queued", "pending", departingMove),
    ),
    yield* capture(
      "thread.handoff.update from no move is refused",
      started("handoff-none"),
      () => handoffUpdate("handoff-none", "pending", null),
    ),
    yield* capture(
      "thread.handoff.update from another state is refused",
      Effect.gen(function* () {
        yield* started("handoff-state");
        yield* patchThread("handoff-state", { handoff: pendingMove });
      }),
      () => handoffUpdate("handoff-state", "departing", null),
    ),
    yield* capture(
      "thread.handoff.update expecting none while moving is refused",
      Effect.gen(function* () {
        yield* started("handoff-absent");
        yield* patchThread("handoff-absent", { handoff: departingMove });
      }),
      () => handoffUpdate("handoff-absent", null, pendingMove),
    ),
    yield* capture(
      "thread.handoff.update accepting while clearing is refused",
      Effect.gen(function* () {
        yield* withCard("handoff-clear-accept", (run) => moveRequest("handoff-clear-accept", run, "move-1", "pending"));
        yield* patchThread("handoff-clear-accept", { handoff: pendingMove });
      }),
      () => handoffUpdate("handoff-clear-accept", "pending", failedMove, { acceptRequestId: "move-1" }),
    ),
    yield* capture(
      "thread.handoff.update accepting an answered request is refused",
      Effect.gen(function* () {
        const run = yield* withCard("handoff-answered", (run) => moveRequest("handoff-answered", run, "move-1", "pending"));
        yield* dispatch(moveRequest("handoff-answered", run, "move-1", "declined"));
      }),
      () => handoffUpdate("handoff-answered", null, pendingMove, { acceptRequestId: "move-1" }),
    ),
    yield* capture(
      "thread.handoff.update accepting an unknown request is refused",
      started("handoff-unknown"),
      () => handoffUpdate("handoff-unknown", null, pendingMove, { acceptRequestId: "move-missing" }),
    ),
    yield* capture(
      "thread.handoff.update on a deleted thread is refused",
      Effect.gen(function* () {
        yield* create("handoff-deleted");
        yield* patchThread("handoff-deleted", { deletedAt: at("2026-12-01T00:00:00.000Z") });
      }),
      () => handoffUpdate("handoff-deleted", null, pendingMove),
    ),
    yield* capture(
      "thread.handoff.update on a missing thread is refused",
      Effect.void,
      () => handoffUpdate("handoff-missing", null, pendingMove),
    ),
    yield* capture(
      "thread.handoff.update failing a move with nothing queued",
      Effect.gen(function* () {
        yield* started("handoff-fail");
        yield* completeRun("handoff-fail");
        yield* patchThread("handoff-fail", { handoff: pendingMove });
      }),
      () => handoffUpdate("handoff-fail", "pending", failedMove),
    ),
    yield* capture(
      "thread.handoff.update clearing a departed move",
      Effect.gen(function* () {
        yield* create("handoff-departed");
        yield* patchThread("handoff-departed", {
          handoff: { state: "departed", handoffId: "handoff-1", environmentId: "env-remote", label: "Laptop", threadId: "thread:remote" },
        });
      }),
      () => handoffUpdate("handoff-departed", "departed", null),
    ),
    yield* capture(
      "thread.handoff.update cancelling a move while a turn runs leaves the queue",
      Effect.gen(function* () {
        yield* twoRuns("handoff-running");
        yield* patchThread("handoff-running", { handoff: pendingMove });
      }),
      () => handoffUpdate("handoff-running", "pending", null),
    ),
    yield* capture(
      "thread.handoff.update cancelling a pending move starts the queue",
      Effect.gen(function* () {
        yield* twoRuns("handoff-cancel");
        yield* completeRun("handoff-cancel");
        yield* patchThread("handoff-cancel", { handoff: pendingMove });
      }),
      () => handoffUpdate("handoff-cancel", "pending", null),
    ),
  ];
});

const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
if (out === undefined) console.log(JSON.stringify(captured, null, 2));
else writeFileSync(resolve(out), `${JSON.stringify(captured, null, 2)}\n`);
