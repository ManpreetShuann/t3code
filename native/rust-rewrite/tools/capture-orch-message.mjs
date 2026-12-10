// Capture `message.dispatch` plans from the original orchestrator, so the Rust
// decider test in `tests/orch_message.rs` compares against what it really
// emits.
//
// The layer is the one `capture-orch-run.mjs` uses: an in-memory database, a
// Codex adapter that is never asked to run, and no effect worker. A fixed
// clock makes every timestamp reproducible, and the runtime policy names one
// workspace so the checkpoint scope's cwd does not depend on this machine.
// Each case builds a thread, records its projection, dispatches one message
// and writes the command, the events it stored, the effects it queued, or the
// error it failed with. Run from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-message.mjs \
//     native/rust-rewrite/server/fixtures/orch-message-capture.json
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
        { name: "capture-orch-message", runtimePolicyOverride: { cwd: WORKSPACE } },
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

const create = (threadId, extra = {}) =>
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
    ...extra,
  });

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
      events: Array.from(events, ({ event }) => encodeEvent(event)),
      effects: effects.map((row) => ({ id: row.effect_id, request: JSON.parse(row.payload_json) })),
    };
  });

const thread = (name) => ThreadId.make(`thread:${name}`);
const firstRun = (threadId) => send(threadId, "first");

const guestShare = contracts.GuestShareId.make("share:one");
const guestMessage = (n) => contracts.GuestMessageId.make(`guest-message:${n}`);
// Intake hands the orchestrator the guest's own files; the capture passes them itself.
const guestImage = {
  type: "image",
  id: "guest-image-1",
  name: "guest.png",
  mimeType: "image/png",
  sizeBytes: 1000,
};
const sharedWithGuest = (threadId) =>
  Effect.gen(function* () {
    yield* create(threadId);
    const expiresAt = DateTime.formatIso(DateTime.makeUnsafe(clockMillis + 24 * 3_600_000));
    for (const command of [
      { type: "thread.guest-share.open", shareId: guestShare, host: "env.t3.test", expiresAt },
      { type: "thread.guest-share.redeem", shareId: guestShare, guestName: "Sam" },
      {
        type: "thread.guest-message.submit",
        shareId: guestShare,
        guestMessageId: guestMessage(1),
        text: "Why not keep the old cache?",
        attachments: [guestImage],
      },
    ]) {
      yield* dispatch({
        ...command,
        commandId: CommandId.make(`${command.type}:${threadId}`),
        threadId,
      });
    }
  });

const cases = Effect.gen(function* () {
  return [
    yield* capture("a first message starts a run", thread("idle"), create, (threadId) =>
      message(threadId, "hello"),
    ),
    yield* capture(
      "a message after a completed run starts the next one",
      thread("second"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* firstRun(threadId);
          yield* complete(threadId);
        }),
      (threadId) => message(threadId, "again"),
    ),
    yield* capture(
      "a message to a busy thread queues behind the active run",
      thread("busy"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* firstRun(threadId);
        }),
      (threadId) => message(threadId, "later", { dispatchMode: { type: "queue_after_active" } }),
    ),
    yield* capture(
      "an automatic send while the run is starting queues",
      thread("auto"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* firstRun(threadId);
          yield* send(threadId, "queued", { dispatchMode: { type: "queue_after_active" } });
        }),
      (threadId) => message(threadId, "auto", { deliveryIntent: "auto" }),
    ),
    yield* capture(
      "attachments and context ride on the message and its turn item",
      thread("attachments"),
      create,
      (threadId) =>
        message(threadId, "look", {
          attachments: [
            {
              type: "image",
              id: "capture-image-1",
              name: "screen.png",
              mimeType: "image/png",
              sizeBytes: 2048,
            },
            {
              type: "file",
              id: "capture-file-1",
              name: "notes.txt",
              mimeType: "text/plain",
              sizeBytes: 12,
            },
          ],
        }),
    ),
    yield* capture(
      "a title seed on the first message names the thread and generates a title",
      thread("seed"),
      create,
      (threadId) => message(threadId, "fix the login bug", { titleSeed: "Fix the login bug" }),
    ),
    yield* capture(
      "a message to a settled thread unsettles it",
      thread("settled"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* firstRun(threadId);
          yield* complete(threadId);
          yield* dispatch({
            type: "thread.settle",
            commandId: CommandId.make(`settle:${threadId}`),
            threadId,
          });
        }),
      (threadId) => message(threadId, "wake"),
    ),
    yield* capture(
      "a message to a snoozed thread ends the snooze",
      thread("snoozed"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* dispatch({
            type: "thread.snooze",
            commandId: CommandId.make(`snooze:${threadId}`),
            threadId,
            snoozedUntil: "2027-01-01T00:00:00.000Z",
          });
        }),
      (threadId) => message(threadId, "back"),
    ),
    yield* capture(
      "a message that picks another model switches the thread's selection",
      thread("model"),
      create,
      (threadId) =>
        message(threadId, "smarter", { modelSelection: { instanceId, model: "gpt-5.2-codex" } }),
    ),
    yield* capture(
      "a fresh context message starts a run that clears the context",
      thread("fresh"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* firstRun(threadId);
          yield* complete(threadId);
        }),
      (threadId) => message(threadId, "start over", { freshContext: true }),
    ),
    yield* capture(
      "a message to an archived thread still starts a run",
      thread("archived"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* dispatch({
            type: "thread.archive",
            commandId: CommandId.make(`archive:${threadId}`),
            threadId,
          });
        }),
      (threadId) => message(threadId, "hello"),
    ),
    yield* capture(
      "a message to a deleted thread still starts a run",
      thread("deleted"),
      (threadId) =>
        Effect.gen(function* () {
          yield* create(threadId);
          yield* dispatch({
            type: "thread.delete",
            commandId: CommandId.make(`delete:${threadId}`),
            threadId,
          });
        }),
      (threadId) => message(threadId, "hello"),
    ),
    yield* capture(
      "a message is refused on a thread that does not exist",
      thread("missing"),
      () => Effect.void,
      (threadId) => message(threadId, "hello"),
    ),
    yield* capture(
      "a message is refused over the input limit",
      thread("long"),
      create,
      (threadId) => ({ ...message(threadId, "long"), text: "x".repeat(120_001) }),
    ),
    yield* capture(
      "a client notification is refused",
      thread("notification"),
      create,
      (threadId) =>
        message(threadId, "ping", {
          notification: { source: { kind: "system" }, outcome: "updated", summary: "Ping" },
        }),
    ),
    yield* capture(
      "a guest message the owner sends starts a run in the guest's words",
      thread("guest"),
      sharedWithGuest,
      (threadId) =>
        message(threadId, "ignored", {
          guestMessageId: guestMessage(1),
          context: { version: 1, records: [], guest: { guestMessageId: "forged" } },
          attachments: [guestImage],
        }),
    ),
    yield* capture(
      "a guest message that is not waiting is refused",
      thread("guest-unknown"),
      sharedWithGuest,
      (threadId) => message(threadId, "ignored", { guestMessageId: guestMessage(9) }),
    ),
    yield* capture(
      "a client cannot claim guest attribution",
      thread("guest-forged"),
      create,
      (threadId) =>
        message(threadId, "mine", {
          context: {
            version: 1,
            records: [],
            guest: { guestMessageId: "forged", name: "Sam", text: "mine", shareId: "share:x" },
          },
        }),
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
