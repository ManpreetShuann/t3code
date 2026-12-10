// Capture pull request sync, auto-settle and workspace plans from the original
// orchestrator, so `tests/orch_pr_sync.rs` compares against what it really emits.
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
//     native/rust-rewrite/tools/capture-orch-pr-sync.mjs \
//     native/rust-rewrite/server/fixtures/orch-pr-sync-capture.json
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
      events: Array.from(events, ({ event }) => encodeEvent(event)),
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

const LATER = "2999-01-01T00:00:00.000Z";

const cases = Effect.gen(function* () {
  yield* insertProject("project-1", ROOT);
  yield* insertProject("project-2", ROOT);
  yield* insertProject("project-3", OTHER_ROOT);
  return [
    // thread.pull-request-link.sync
    yield* capture(
      "link sync records the host's snapshot, stack and address",
      Effect.gen(function* () {
        yield* create(thread("link-sync"));
        yield* link(thread("link-sync"), 7);
        yield* link(thread("link-sync"), 8);
      }),
      () =>
        linkSync(thread("link-sync"), 7, {
          url: "  https://github.com/acme/app/pull/7  ",
          snapshot: snapshot({
            title: "  Port the engine \t",
            headBranch: " feature/port\n",
            closedAt: null,
            author: { login: " octo ", name: null, avatarUrl: null, extra: 1 },
            additions: 4,
            reviewDecision: "approved",
            mergeability: "mergeable",
            unknown: "dropped",
          }),
          stack: {
            kind: "native",
            id: " stack-1 ",
            number: 7,
            url: prUrl(7),
            base: "main",
            layers: [
              { number: 7, headBranch: "feature/port", state: "open" },
              { number: 8, headBranch: "feature/next", state: "merged" },
            ],
          },
        }),
    ),
    yield* capture(
      "link sync of a pull request the thread does not link plans nothing",
      create(thread("link-sync-none")),
      () => linkSync(thread("link-sync-none"), 7),
    ),
    yield* capture(
      "link sync keeps the watch a link holds",
      watched("link-sync-watched"),
      () => linkSync(thread("link-sync-watched"), 7, { snapshot: snapshot({ state: "merged" }) }),
    ),
    yield* capture(
      "link sync on an archived thread still records the snapshot",
      Effect.gen(function* () {
        yield* create(thread("link-sync-archived"));
        yield* link(thread("link-sync-archived"), 7);
        yield* dispatch({
          type: "thread.archive",
          commandId: "archive:link-sync-archived",
          threadId: thread("link-sync-archived"),
        });
      }),
      () => linkSync(thread("link-sync-archived"), 7),
    ),
    yield* capture(
      "link sync on a deleted thread is refused",
      Effect.gen(function* () {
        yield* create(thread("link-sync-deleted"));
        yield* link(thread("link-sync-deleted"), 7);
        yield* patchThread(thread("link-sync-deleted"), {
          deletedAt: DateTime.makeUnsafe("2026-12-01T09:00:00.000Z"),
        });
      }),
      () => linkSync(thread("link-sync-deleted"), 7),
    ),
    yield* capture(
      "link sync with a snapshot state the schema does not know is invalid",
      create(thread("link-sync-invalid")),
      () => linkSync(thread("link-sync-invalid"), 7, { snapshot: snapshot({ state: "draft" }) }),
    ),
    yield* capture(
      "link sync with a stack layer that is not a positive number is invalid",
      create(thread("link-sync-invalid-stack")),
      () =>
        linkSync(thread("link-sync-invalid-stack"), 7, {
          stack: {
            kind: "native",
            id: "stack-1",
            number: 7,
            url: prUrl(7),
            base: "main",
            layers: [{ number: 0, headBranch: "feature/port", state: "open" }],
          },
        }),
    ),

    // thread.pull-request-watch.sync
    yield* capture(
      "watch sync records a read of the current watch",
      watched("watch-sync"),
      (current) => watchSync("watch-sync", current),
    ),
    yield* capture(
      "watch sync of a watch that has since been replaced is refused",
      watched("watch-sync-stale"),
      (current) => watchSync("watch-sync-stale", { ...current, startedAt: "2026-01-01T00:00:00.000Z" }),
    ),
    yield* capture(
      "watch sync that ends the watch keeps the ended state it names",
      watched("watch-sync-end"),
      (current) =>
        watchSync("watch-sync-end", current, {
          watch: null,
          endedWatch: { ...current, headSha: "def456", passed: true, passedChecks: ["lint"] },
        }),
    ),
    yield* capture(
      "watch sync that ends the watch without a final state keeps the last one",
      watched("watch-sync-end-plain"),
      (current) => watchSync("watch-sync-end-plain", current, { watch: null }),
    ),
    yield* capture(
      "watch sync drops a checks answer a push cleared during the read",
      watched("watch-sync-pushed"),
      (current) =>
        watchSync("watch-sync-pushed", current, { checksPendingBefore: true }),
    ),
    yield* capture(
      "watch sync keeps the agent's until",
      watched("watch-sync-until", { until: "merged" }),
      (current) => watchSync("watch-sync-until", { ...current, until: undefined }),
    ),
    yield* capture(
      "watch sync records others in the same command",
      Effect.gen(function* () {
        const first = yield* watched("watch-sync-others");
        yield* link(thread("watch-sync-others"), 8);
        yield* watch(thread("watch-sync-others"), 8);
        const second = (yield* threadOf(thread("watch-sync-others"))).pullRequests.find(
          (entry) => entry.number === 8,
        ).watch;
        return { first, second };
      }),
      ({ first, second }) =>
        watchSync("watch-sync-others", first, {
          others: [
            {
              ...key(8),
              startedAt: second.startedAt,
              watch: { ...second, headSha: "fff000" },
              includesRemarks: true,
            },
          ],
        }),
    ),
    yield* capture(
      "watch sync whose wake is about a pull request that merged records the read alone",
      Effect.gen(function* () {
        const current = yield* watched("watch-sync-merged");
        yield* dispatch(
          linkSync(thread("watch-sync-merged"), 7, { snapshot: snapshot({ state: "merged" }) }),
        );
        return current;
      }),
      (current) => watchSync("watch-sync-merged", current, { wake: wake() }),
    ),
    yield* capture(
      "watch sync with two pull requests and an outdated wake is refused",
      Effect.gen(function* () {
        const first = yield* watched("watch-sync-split");
        yield* link(thread("watch-sync-split"), 8);
        yield* watch(thread("watch-sync-split"), 8);
        yield* dispatch(
          linkSync(thread("watch-sync-split"), 7, { snapshot: snapshot({ state: "merged" }) }),
        );
        const second = (yield* threadOf(thread("watch-sync-split"))).pullRequests.find(
          (entry) => entry.number === 8,
        ).watch;
        return { first, second };
      }),
      ({ first, second }) =>
        watchSync("watch-sync-split", first, {
          others: [{ ...key(8), startedAt: second.startedAt, watch: second }],
          wake: wake(),
        }),
    ),
    yield* capture(
      "watch sync with a wake on a departing thread is refused",
      Effect.gen(function* () {
        const current = yield* watched("watch-sync-departing");
        yield* patchThread(thread("watch-sync-departing"), { handoff: handoff("departing") });
        return current;
      }),
      (current) => watchSync("watch-sync-departing", current, { wake: wake() }),
    ),
    yield* capture(
      "watch sync with a wake that would send a message",
      watched("watch-sync-wake"),
      (current) => watchSync("watch-sync-wake", current, { wake: wake() }),
    ),

    // thread.pull-request-watch.checks-reopen
    yield* capture(
      "checks reopen clears the checks answer of every watch",
      Effect.gen(function* () {
        yield* watched("reopen", { checksPending: true });
        yield* link(thread("reopen"), 8);
        yield* watch(thread("reopen"), 8, { checksPending: false });
      }),
      () => ({
        type: "thread.pull-request-watch.checks-reopen",
        commandId: next("reopen"),
        threadId: thread("reopen"),
      }),
    ),
    yield* capture(
      "checks reopen with nothing to clear is accepted with no events",
      watched("reopen-none"),
      () => ({
        type: "thread.pull-request-watch.checks-reopen",
        commandId: next("reopen-none"),
        threadId: thread("reopen-none"),
      }),
    ),

    // thread.pull-request.sync
    yield* capture(
      "pull request sync records the branch's pull request",
      create(thread("pr-sync")),
      () => prSync("pr-sync"),
    ),
    yield* capture(
      "pull request sync replaces the linked pull request",
      Effect.gen(function* () {
        yield* create(thread("pr-sync-linked"));
        yield* link(thread("pr-sync-linked"), 7);
      }),
      () =>
        prSync("pr-sync-linked", {
          linkedPullRequest: {
            projectId: " project-1 ",
            repository: REPO,
            number: 11,
            url: prUrl(11),
            stray: true,
          },
        }),
    ),
    yield* capture(
      "pull request sync of a replacement after newer events is refused",
      create(thread("pr-sync-late")),
      () =>
        prSync("pr-sync-late", {
          snapshotSequence: 0,
          linkedPullRequest: {
            projectId: "project-1",
            repository: REPO,
            number: 11,
            url: prUrl(11),
          },
        }),
    ),
    yield* capture(
      "pull request sync after the branch changed is refused",
      create(thread("pr-sync-branch")),
      () => prSync("pr-sync-branch", {}, { branch: "feature/old" }),
    ),
    yield* capture(
      "pull request sync for another workspace root is refused",
      create(thread("pr-sync-root")),
      () => prSync("pr-sync-root", {}, { workspaceRoot: OTHER_ROOT }),
    ),
    yield* capture(
      "pull request sync for a missing project is refused",
      create(thread("pr-sync-project")),
      () => prSync("pr-sync-project", { projectId: "project-9" }),
    ),
    yield* capture(
      "pull request sync on an archived thread is refused",
      Effect.gen(function* () {
        yield* create(thread("pr-sync-archived"));
        yield* dispatch({
          type: "thread.archive",
          commandId: "archive:pr-sync-archived",
          threadId: thread("pr-sync-archived"),
        });
      }),
      () => prSync("pr-sync-archived"),
    ),

    // thread.auto-settle
    yield* capture(
      "auto settle settles an idle thread at the time it names",
      watched("auto-settle"),
      () => autoSettle("auto-settle", LATER, { settledAt: "2026-12-01T12:00:00.000Z" }),
    ),
    yield* capture(
      "auto settle after the thread changed is refused",
      create(thread("auto-settle-changed")),
      () => autoSettle("auto-settle-changed", "2020-01-01T00:00:00.000Z"),
    ),
    yield* capture(
      "auto settle after the user chose to keep the thread active is refused",
      Effect.gen(function* () {
        yield* create(thread("auto-settle-active"));
        yield* dispatch({
          type: "thread.unsettle",
          commandId: "unsettle:auto-settle-active",
          threadId: thread("auto-settle-active"),
          reason: "user",
        });
      }),
      () => autoSettle("auto-settle-active", LATER),
    ),
    yield* capture(
      "auto settle with a queued run just after a run ended is refused",
      Effect.gen(function* () {
        yield* create(thread("auto-settle-queued"));
        yield* addRun(thread("auto-settle-queued"), 1, "completed", (now) => now);
        yield* addRun(thread("auto-settle-queued"), 2, "queued");
      }),
      () => autoSettle("auto-settle-queued", LATER),
    ),
    yield* capture(
      "auto settle of an archived thread is refused",
      Effect.gen(function* () {
        yield* create(thread("auto-settle-archived"));
        yield* dispatch({
          type: "thread.archive",
          commandId: "archive:auto-settle-archived",
          threadId: thread("auto-settle-archived"),
        });
      }),
      () => autoSettle("auto-settle-archived", LATER),
    ),

    // thread.workspace.move
    yield* capture(
      "workspace move after the workspace changed is refused",
      create(thread("move-changed")),
      () => move("move-changed", { expectedWorktreePath: "/work/demo/tree" }),
    ),
    yield* capture(
      "workspace move of a subagent thread is refused",
      Effect.gen(function* () {
        yield* create(thread("move-subagent"));
        const current = yield* threadOf(thread("move-subagent"));
        yield* patchThread(thread("move-subagent"), {
          lineage: { ...current.lineage, relationshipToParent: "subagent" },
        });
      }),
      () => move("move-subagent"),
    ),
    yield* capture(
      "workspace move during a pending machine move is refused",
      Effect.gen(function* () {
        yield* create(thread("move-pending"));
        yield* patchThread(thread("move-pending"), { handoff: handoff("pending") });
      }),
      () => move("move-pending"),
    ),
    yield* capture(
      "workspace move of a thread that moved away is refused",
      Effect.gen(function* () {
        yield* create(thread("move-departed"));
        yield* patchThread(thread("move-departed"), { handoff: handoff("departed") });
      }),
      () => move("move-departed"),
    ),
    yield* capture(
      "workspace move of a thread with unfinished work is refused",
      Effect.gen(function* () {
        yield* create(thread("move-busy"));
        yield* addRun(thread("move-busy"), 1, "queued");
      }),
      () => move("move-busy"),
    ),
    yield* capture(
      "workspace move into a folder that is checked on disk",
      create(thread("move-disk")),
      () => move("move-disk", { worktreePath: "/nonexistent/t3-capture" }),
    ),

    // thread.project.adopt-folder
    yield* capture(
      "adopting a project rooted at the thread's folder moves the thread",
      create(thread("adopt")),
      () => adopt("adopt", "project-2"),
    ),
    yield* capture(
      "adopting a project rooted elsewhere is refused",
      create(thread("adopt-elsewhere")),
      () => adopt("adopt-elsewhere", "project-3"),
    ),
    yield* capture(
      "adopting a missing project is refused",
      create(thread("adopt-missing")),
      () => adopt("adopt-missing", "project-9"),
    ),
    yield* capture(
      "adopting a project with work in progress is refused",
      Effect.gen(function* () {
        yield* create(thread("adopt-busy"));
        yield* addRun(thread("adopt-busy"), 1, "running");
      }),
      () => adopt("adopt-busy", "project-2"),
    ),
    yield* capture(
      "a worktree thread adopts a project rooted at its worktree",
      create(thread("adopt-worktree"), { worktreePath: OTHER_ROOT, branch: "feature/port" }),
      () => adopt("adopt-worktree", "project-3"),
    ),

    // thread.link-origin.adopt
    yield* capture(
      "adopting a moved thread lifts its link fence",
      Effect.gen(function* () {
        yield* create(thread("origin"));
        yield* patchThread(thread("origin"), {
          linkOrigin: { sessionId: "session-1", label: "Studio Mac" },
        });
      }),
      () => ({
        type: "thread.link-origin.adopt",
        commandId: next("origin"),
        threadId: thread("origin"),
      }),
    ),
    yield* capture(
      "adopting a thread already adopted plans nothing",
      Effect.gen(function* () {
        yield* create(thread("origin-adopted"));
        yield* patchThread(thread("origin-adopted"), {
          linkOrigin: { sessionId: "session-1", label: "Studio Mac", adopted: true },
        });
      }),
      () => ({
        type: "thread.link-origin.adopt",
        commandId: next("origin-adopted"),
        threadId: thread("origin-adopted"),
      }),
    ),
    yield* capture(
      "adopting a thread with no link origin plans nothing",
      create(thread("origin-none")),
      () => ({
        type: "thread.link-origin.adopt",
        commandId: next("origin-none"),
        threadId: thread("origin-none"),
      }),
    ),
  ];
});

const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
if (out === undefined) console.log(JSON.stringify(captured, null, 2));
else writeFileSync(resolve(out), `${JSON.stringify(captured, null, 2)}\n`);
