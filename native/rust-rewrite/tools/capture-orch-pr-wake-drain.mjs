// Capture how the original's queue drain treats a queued pull request watch wake, so
// `tests/orch_pr_wake_drain.rs` compares against what it really emits: the wake that
// starts, the one cancelled as stale, and the multi-pull-request wake rewritten to the
// pull requests still watched. Each event keeps the command id it was stored under, empty
// for the drain's own system writes.
//
// Same layer as `capture-orch-fork.mjs`. Client commands are decoded through the
// original's JSON codec first, as `orchestration.dispatchCommand` decodes them, and
// a payload the codec refuses is recorded as `invalid`. Internal commands are
// dispatched as built, as the reactors build them. Each case records the thread's
// projection, its latest sequence, the project rows the command reads, the clock
// reading before the dispatch, and the events and effects it stored, or the
// refusal's tag and the detail `userFacingDispatchErrorMessage` reports. Run from
// the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-pr-wake-drain.mjs \
//     native/rust-rewrite/server/fixtures/orch-pr-wake-drain-capture.json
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
const Option = await pkg("effect/Option");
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
const ProjectStore = await src("orchestration-v2/ProjectStore.ts");
const ProviderAdapterRegistry = await src("orchestration-v2/ProviderAdapterRegistry.ts");
const ThreadManagementService = await src("orchestration-v2/ThreadManagementService.ts");
const ProviderReplayHarness = await src("orchestration-v2/testkit/ProviderReplayHarness.ts");
const { userFacingDispatchErrorMessage } = await src("orchestration-v2/UserFacingErrors.ts");

const { OrchestrationV2Command, OrchestrationV2DomainEvent, OrchestrationV2ThreadProjection } =
  contracts;
const decodeClient = Schema.decodeUnknownSync(Schema.toCodecJson(OrchestrationV2Command));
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
      ProjectStore.layer.pipe(Layer.provide(database)),
      ProviderReplayHarness.layerWithRegistry(
        { name: "capture-orch-pr-sync" },
        ProviderAdapterRegistry.layerFromAdapters([adapter]),
        { databaseLayer: database, runEffectWorker: false, threadGroupsEnabled: true },
      ),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(CommandReceiptStore.layer.pipe(Layer.provide(database))),
);

const { CommandId, ThreadId, ProjectId, EventId } = contracts;
const thread = (name) => ThreadId.make(`thread:${name}`);
const HOST = "github.com";
const REPO = "acme/app";
const ROOT = "/work/demo";
const OTHER_ROOT = "/work/other";
const prUrl = (number) => `https://github.com/acme/app/pull/${number}`;
const key = (number) => ({ host: HOST, repository: REPO, number });

const CLIENT_TYPES = new Set(
  OrchestrationV2Command.members.map((member) => member.fields.type.literal),
);

const live = (command) =>
  command.createdAt === undefined
    ? command
    : { ...command, createdAt: DateTime.makeUnsafe(command.createdAt) };

const dispatch = (command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    yield* orchestrator.dispatch(
      CLIENT_TYPES.has(command.type) ? decodeClient(command) : live(command),
    );
  });

const create = (threadId, extra = {}) =>
  dispatch({
    type: "thread.create",
    commandId: `create:${threadId}`,
    threadId,
    projectId: "project-1",
    title: "Capture",
    modelSelection: { instanceId, model: "gpt-5.1-codex" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    createdBy: "user",
    creationSource: "web",
    ...extra,
  });

let counter = 0;
const next = (label) => `${label}:${++counter}`;

const link = (threadId, number) =>
  dispatch({
    type: "thread.pull-request.link",
    commandId: next(`link:${threadId}`),
    threadId,
    ...key(number),
    url: prUrl(number),
    source: "manual",
  });

const watch = (threadId, number, extra = {}) =>
  dispatch({
    type: "thread.pull-request.watch",
    commandId: next(`watch:${threadId}`),
    threadId,
    ...key(number),
    watching: true,
    ...extra,
  });

const snapshot = (overrides = {}) => ({
  state: "open",
  title: "Port the engine",
  headBranch: "feature/port",
  baseBranch: "main",
  isDraft: false,
  updatedAt: "2026-12-01T09:00:00.000Z",
  syncedAt: "2026-12-01T09:30:00.000Z",
  checksState: "pending",
  ...overrides,
});

const linkSync = (threadId, number, extra = {}) => ({
  type: "thread.pull-request-link.sync",
  commandId: next(`link-sync:${threadId}`),
  threadId,
  ...key(number),
  snapshot: snapshot(),
  stack: null,
  ...extra,
});

const projectionOf = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projection = yield* Effect.option(orchestrator.getThreadProjection(threadId));
    return projection._tag === "Some" ? encodeProjection(projection.value) : null;
  });

const threadOf = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    return (yield* orchestrator.getThreadProjection(threadId)).thread;
  });

/** Folds a changed thread straight into the projection, for states no command reaches here. */
const patchThread = (threadId, patch) =>
  Effect.gen(function* () {
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const current = yield* threadOf(threadId);
    yield* projections.apply({
      id: EventId.make(next(`event:${threadId}:patch`)),
      type: "thread.metadata-updated",
      threadId,
      providerInstanceId: current.providerInstanceId,
      occurredAt: current.updatedAt,
      payload: { ...current, ...patch },
    });
  });

const addRun = (threadId, ordinal, status, completedAt) =>
  Effect.gen(function* () {
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const now = yield* DateTime.now;
    const id = `run:${threadId}:${ordinal}`;
    yield* projections.apply({
      id: EventId.make(next(`event:${threadId}:run`)),
      type: "run.created",
      threadId,
      runId: id,
      occurredAt: now,
      payload: {
        id,
        threadId,
        ordinal,
        status,
        providerInstanceId: instanceId,
        modelSelection: { instanceId, model: "gpt-5.1-codex" },
        providerThreadId: null,
        rootNodeId: null,
        activeAttemptId: null,
        checkpointId: null,
        contextHandoffId: null,
        userMessageId: `message:${id}`,
        requestedAt: now,
        startedAt: status === "queued" ? null : now,
        completedAt: completedAt === undefined ? null : completedAt(now),
        queuePosition: status === "queued" ? 1 : null,
      },
    });
  });

const insertProject = (projectId, workspaceRoot, archivedAt = null) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    yield* sql`
      INSERT INTO projection_projects
        (project_id, title, workspace_root, scripts_json, archived_at, created_at, updated_at)
      VALUES (${projectId}, ${projectId}, ${workspaceRoot}, '[]', ${archivedAt},
        '2026-12-01T08:00:00.000Z', '2026-12-01T08:00:00.000Z')`;
  });

const projectRows = (ids) =>
  Effect.gen(function* () {
    const projects = yield* ProjectStore.ProjectStoreV2;
    const rows = [];
    for (const id of new Set(ids.filter((id) => id !== undefined))) {
      const row = yield* projects.get(ProjectId.make(id));
      if (Option.isSome(row)) {
        rows.push({
          id,
          workspaceRoot: row.value.workspaceRoot,
          archived: row.value.archivedAt != null,
        });
      }
    }
    return rows;
  });

const capture = (label, prepare, command) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const eventStore = yield* EventStore.EventStoreV2;
    const sql = yield* SqlClient.SqlClient;
    const prepared = yield* prepare;
    const dispatched = command(prepared);
    const before = yield* projectionOf(dispatched.threadId);
    const projects = yield* projectRows([before?.thread?.projectId, dispatched.projectId]);
    const sequence = yield* eventStore.latestSequence({ threadId: dispatched.threadId });
    const afterSequence = yield* eventStore.latestSequence({});
    const queued = new Set(
      (yield* sql`SELECT effect_id FROM orchestration_v2_effect_outbox`).map((row) => row.effect_id),
    );
    let decoded;
    try {
      decoded = CLIENT_TYPES.has(dispatched.type) ? decodeClient(dispatched) : live(dispatched);
    } catch (error) {
      return { label, accepted: false, invalid: true, command: dispatched, before, projects, sequence };
    }
    const at = DateTime.formatIso(yield* DateTime.now);
    const outcome = yield* Effect.exit(orchestrator.dispatch(decoded));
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
      at,
      before,
      projects,
      sequence,
      events: Array.from(events, ({ event, commandId }) => ({
        commandId: commandId ?? null,
        event: encodeEvent(event),
      })),
      effects: effects.map((row) => ({ id: row.effect_id, request: JSON.parse(row.payload_json) })),
    };
  });

const watched = (name, extra = {}) =>
  Effect.gen(function* () {
    yield* create(thread(name));
    yield* link(thread(name), 7);
    yield* watch(thread(name), 7, extra);
    return (yield* threadOf(thread(name))).pullRequests.find((entry) => entry.number === 7).watch;
  });

const watchSync = (name, current, extra = {}) => ({
  type: "thread.pull-request-watch.sync",
  commandId: next(`watch-sync:${name}`),
  threadId: thread(name),
  ...key(7),
  startedAt: current.startedAt,
  watch: {
    ...current,
    headSha: "abc123",
    failedChecks: ["lint"],
    passed: false,
    checksPending: false,
    awaitingBaseline: undefined,
  },
  ...extra,
});

const wake = (extra = {}) => ({
  messageId: next("message:wake"),
  text: "Checks failed on the pull request.",
  notification: {
    source: { kind: "monitor" },
    outcome: "updated",
    summary: "Checks failed",
  },
  ...extra,
});

const prSync = (name, extra = {}, expected = {}) => ({
  type: "thread.pull-request.sync",
  commandId: next(`pr-sync:${name}`),
  threadId: thread(name),
  projectId: "project-1",
  snapshotSequence: 1000,
  expected: {
    workspaceRoot: ROOT,
    branch: null,
    worktreePath: null,
    linkedPullRequest: null,
    branchPullRequest: null,
    ...expected,
  },
  branchPullRequest: {
    projectId: "project-1",
    repository: REPO,
    number: 9,
    url: prUrl(9),
  },
  ...extra,
});

const autoSettle = (name, snapshotAt, extra = {}) => ({
  type: "thread.auto-settle",
  commandId: next(`auto-settle:${name}`),
  threadId: thread(name),
  snapshotAt,
  ...extra,
});

const move = (name, extra = {}) => ({
  type: "thread.workspace.move",
  commandId: next(`move:${name}`),
  threadId: thread(name),
  projectId: "project-2",
  worktreePath: null,
  expectedProjectId: "project-1",
  expectedWorktreePath: null,
  ...extra,
});

const adopt = (name, projectId) => ({
  type: "thread.project.adopt-folder",
  commandId: next(`adopt:${name}`),
  threadId: thread(name),
  projectId,
});

const handoff = (state) => ({
  state,
  handoffId: "handoff-1",
  environmentId: "environment-2",
  label: "Studio Mac",
  ...(state === "departed" ? { threadId: "thread:remote" } : {}),
});

const send = (name, text, extra = {}) => ({
  type: "message.dispatch",
  commandId: `send:${name}:${text}`,
  threadId: thread(name),
  messageId: `message:${name}:${text}`,
  text,
  attachments: [],
  dispatchMode: { type: "start_immediately" },
  createdBy: "user",
  creationSource: "web",
  ...extra,
});

const completeRunOne = (threadId) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const projection = yield* orchestrator.getThreadProjection(threadId);
    const run = projection.runs.find((candidate) => candidate.ordinal === 1);
    const instant = yield* DateTime.now;
    yield* projections.apply({
      id: EventId.make(next(`event:${threadId}:completed`)),
      type: "run.updated",
      threadId,
      runId: run.id,
      occurredAt: instant,
      payload: { ...run, status: "completed", startedAt: instant, completedAt: instant },
    });
  });

// A watched thread running one message, with a wake queued behind it and the run since ended.
const queuedWake = (name, wakeExtra = {}, syncExtra = {}) =>
  Effect.gen(function* () {
    const current = yield* watched(name);
    yield* dispatch(send(name, "one"));
    yield* dispatch(watchSync(name, current, { wake: wake(wakeExtra), ...syncExtra }));
    return current;
  });

const finish = (name) => completeRunOne(thread(name));

const cases = Effect.gen(function* () {
  yield* insertProject("project-1", ROOT);
  const trigger = (name) => () => send(name, "three");
  const ended = (name, prepare) =>
    Effect.gen(function* () {
      const prepared = yield* prepare;
      yield* finish(name);
      return prepared;
    });
  const unwatch = (name, number) => dispatch({
    type: "thread.pull-request.watch",
    commandId: next(`unwatch:${name}`),
    threadId: thread(name),
    ...key(number),
    watching: false,
  });
  const sections = [
    { text: "Checks failed on 7.", outcome: "updated", summary: "Checks failed" },
    { text: "Comments on 8.", outcome: "updated", summary: "New comments" },
  ];
  const twoQueued = (name, wakeExtra = { sections }) =>
    Effect.gen(function* () {
      yield* watched(name);
      yield* link(thread(name), 8);
      yield* watch(thread(name), 8);
      const threadNow = yield* threadOf(thread(name));
      const first = threadNow.pullRequests.find((entry) => entry.number === 7).watch;
      const second = threadNow.pullRequests.find((entry) => entry.number === 8).watch;
      yield* dispatch(send(name, "one"));
      yield* dispatch(
        watchSync(name, first, {
          others: [{ ...key(8), startedAt: second.startedAt, watch: { ...second, headSha: "fff000" } }],
          wake: wake(wakeExtra),
        }),
      );
    });
  return [
    yield* capture(
      "a current wake starts when a send finds the run ended",
      ended("drain-current", queuedWake("drain-current")),
      trigger("drain-current"),
    ),
    yield* capture(
      "a wake whose watch ended since is cancelled",
      ended(
        "drain-unwatched",
        Effect.gen(function* () {
          yield* queuedWake("drain-unwatched");
          yield* unwatch("drain-unwatched", 7);
        }),
      ),
      trigger("drain-unwatched"),
    ),
    yield* capture(
      "a cancelled wake gives way to the message queued behind it",
      ended(
        "drain-behind",
        Effect.gen(function* () {
          yield* queuedWake("drain-behind");
          yield* dispatch(send("drain-behind", "two", { dispatchMode: { type: "queue_after_active" } }));
          yield* unwatch("drain-behind", 7);
        }),
      ),
      trigger("drain-behind"),
    ),
    yield* capture(
      "a wake for an older head is cancelled",
      ended(
        "drain-head",
        Effect.gen(function* () {
          const current = yield* queuedWake("drain-head");
          yield* dispatch(
            watchSync("drain-head", current, {
              watch: { ...current, headSha: "def456", failedChecks: [], passed: false, checksPending: true },
            }),
          );
        }),
      ),
      trigger("drain-head"),
    ),
    yield* capture(
      "a wake that ended its watch starts while the final notice stands",
      ended("drain-final", queuedWake("drain-final", {}, { watch: null })),
      trigger("drain-final"),
    ),
    yield* capture(
      "a wake over two watched pull requests starts as it is",
      ended("drain-two", twoQueued("drain-two")),
      trigger("drain-two"),
    ),
    yield* capture(
      "a wake over two pull requests is rewritten to the one still watched",
      ended(
        "drain-two-left",
        Effect.gen(function* () {
          yield* twoQueued("drain-two-left");
          yield* unwatch("drain-two-left", 7);
        }),
      ),
      trigger("drain-two-left"),
    ),
    yield* capture(
      "a wake over two pull requests whose second is stale is rewritten to the first",
      ended(
        "drain-two-first",
        Effect.gen(function* () {
          yield* twoQueued("drain-two-first");
          yield* unwatch("drain-two-first", 8);
        }),
      ),
      trigger("drain-two-first"),
    ),
    yield* capture(
      "a wake over two pull requests with both stale is cancelled",
      ended(
        "drain-two-none",
        Effect.gen(function* () {
          yield* twoQueued("drain-two-none");
          yield* unwatch("drain-two-none", 7);
          yield* unwatch("drain-two-none", 8);
        }),
      ),
      trigger("drain-two-none"),
    ),
    yield* capture(
      "a wake over two pull requests without sections is left whole",
      ended("drain-two-bare", twoQueued("drain-two-bare", {})),
      trigger("drain-two-bare"),
    ),
  ];
});

const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
if (out === undefined) console.log(JSON.stringify(captured, null, 2));
else writeFileSync(resolve(out), `${JSON.stringify(captured, null, 2)}\n`);
