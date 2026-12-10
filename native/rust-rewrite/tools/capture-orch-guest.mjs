// Capture guest share plans from the original orchestrator, so the Rust
// decider tests in `tests/orch_guest.rs` compare against what it really emits.
//
// Each thread is built through the original `OrchestratorV2` on an in-memory
// database (the layer `GuestShare.test.ts` uses, with no provider ever
// reached) and walked through a list of commands. A labelled step records the
// thread projection before it, the command, whether it was accepted, the
// detail a refusal reports, the events it stored and the effects it queued.
// Run from the original checkout's `apps/server`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/capture-orch-guest.mjs \
//     native/rust-rewrite/server/fixtures/orch-guest-capture.json
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const server = process.cwd();
const src = (path) => import(pathToFileURL(`${server}/src/${path}`).href);
const require = createRequire(`${server}/package.json`);
const pkg = (name) => import(pathToFileURL(require.resolve(name)).href);
const contracts = await import(pathToFileURL(resolve(server, "../../packages/contracts/src/index.ts")).href);

const Cause = await pkg("effect/Cause");
const Effect = await pkg("effect/Effect");
const Exit = await pkg("effect/Exit");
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
  openSession: () => Effect.die("Guest shares never reach a provider"),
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
        { name: "capture-orch-guest" },
        ProviderAdapterRegistry.layerFromAdapters([adapter]),
        { databaseLayer: database, runEffectWorker: false },
      ),
    ),
  ),
  Layer.provideMerge(ServerSettings.layerTest()),
  Layer.provideMerge(CommandReceiptStore.layer.pipe(Layer.provide(database))),
);

const { CommandId, ThreadId, ProjectId } = contracts;
const HOST = "env.t3.test";

let counter = 0;
const nextId = (label) => CommandId.make(`${label}:${++counter}`);

const create = (threadId) => ({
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

const inHours = (hours) =>
  DateTime.now.pipe(Effect.map((now) => DateTime.formatIso(DateTime.add(now, { hours }))));

const open = (threadId, shareId, expiresAt) => ({
  type: "thread.guest-share.open",
  commandId: nextId("open"),
  threadId,
  shareId,
  host: HOST,
  expiresAt,
});
const redeem = (threadId, shareId, guestName = "Sam") => ({
  type: "thread.guest-share.redeem",
  commandId: nextId("redeem"),
  threadId,
  shareId,
  guestName,
});
const submit = (threadId, shareId, guestMessageId, text, attachments) => ({
  type: "thread.guest-message.submit",
  commandId: nextId("submit"),
  threadId,
  shareId,
  guestMessageId,
  text,
  ...(attachments === undefined ? {} : { attachments }),
});
const dismiss = (threadId, guestMessageId) => ({
  type: "thread.guest-message.dismiss",
  commandId: nextId("dismiss"),
  threadId,
  guestMessageId,
});
const close = (threadId) => ({
  type: "thread.guest-share.close",
  commandId: nextId("close"),
  threadId,
});
const image = (id, sizeBytes) => ({
  type: "image",
  id,
  name: `${id}.png`,
  mimeType: "image/png",
  sizeBytes,
});

const step = (label, command) => ({ label, command });
const quiet = (command) => ({ label: undefined, command });

/** Runs `steps` on a fresh thread; a labelled step is captured. */
const walk = (threadId, steps) =>
  Effect.gen(function* () {
    const orchestrator = yield* Orchestrator.OrchestratorV2;
    const eventStore = yield* EventStore.EventStoreV2;
    const sql = yield* SqlClient.SqlClient;
    yield* orchestrator.dispatch(create(threadId));
    const captured = [];
    for (const { label, command } of steps) {
      if (label === undefined) {
        yield* orchestrator.dispatch(command);
        continue;
      }
      const before = encodeProjection(yield* orchestrator.getThreadProjection(threadId));
      const afterSequence = yield* eventStore.latestSequence({ threadId });
      const queued = new Set(
        (yield* sql`SELECT effect_id FROM orchestration_v2_effect_outbox`).map(
          (row) => row.effect_id,
        ),
      );
      const now = DateTime.formatIso(yield* DateTime.now);
      const outcome = yield* Effect.exit(orchestrator.dispatch(command));
      const events = yield* eventStore.read({ threadId, afterSequence }).pipe(Stream.runCollect);
      const effects = (yield* sql`
        SELECT effect_id, payload_json FROM orchestration_v2_effect_outbox
        ORDER BY created_at, rowid`).filter((row) => !queued.has(row.effect_id));
      const error = Exit.isFailure(outcome) ? Cause.squash(outcome.cause) : undefined;
      captured.push({
        label,
        now,
        accepted: Exit.isSuccess(outcome),
        ...(error === undefined
          ? {}
          : { rejection: { tag: error._tag, detail: userFacingDispatchErrorMessage(error) } }),
        command,
        before,
        events: Array.from(events, ({ event }) => encodeEvent(event)),
        effects: effects.map((row) => ({
          id: row.effect_id,
          request: JSON.parse(row.payload_json),
        })),
      });
    }
    return captured;
  });

const cases = Effect.gen(function* () {
  const tomorrow = yield* inHours(24);
  const a = ThreadId.make("thread:guest-a");
  const one = contracts.GuestShareId.make("share:one");
  const m = (n) => contracts.GuestMessageId.make(`guest-message:${n}`);
  const lifecycle = yield* walk(a, [
    step("open shares a thread", open(a, one, tomorrow)),
    step("redeem refuses another share id", redeem(a, contracts.GuestShareId.make("share:other"))),
    step("submit refuses a link nobody redeemed", submit(a, one, m(0), "Too early")),
    step("redeem names the guest", redeem(a, one)),
    step("redeem refuses a second guest", redeem(a, one, "Alex")),
    step("submit records a waiting message", submit(a, one, m(1), "Why not keep the old cache?")),
    step(
      "submit keeps the attached files",
      submit(a, one, m(2), "", [image("attachment-two", 1000)]),
    ),
    step(
      "open refuses to replace a link with waiting messages",
      open(a, contracts.GuestShareId.make("share:replacement"), tomorrow),
    ),
    step("dismiss releases the message's files", dismiss(a, m(2))),
    step("dismiss refuses a message that is not waiting", dismiss(a, m(2))),
    step("dismiss refuses an unknown message", dismiss(a, m(99))),
    quiet(submit(a, one, m(3), "Third", [image("attachment-three", 2000)])),
    quiet(submit(a, one, m(4), "Fourth")),
    step("submit refuses a fourth waiting message", submit(a, one, m(5), "Fifth")),
    step("close drops the share and its waiting files", close(a)),
    step("close again changes nothing", close(a)),
    step("dismiss refuses a thread with no link", dismiss(a, m(1))),
    step("submit refuses a closed link", submit(a, one, m(6), "Late")),
    step("open replaces an ended share", open(a, contracts.GuestShareId.make("share:two"), tomorrow)),
  ]);

  const b = ThreadId.make("thread:guest-settled");
  const settled = yield* walk(b, [
    quiet(open(b, one, tomorrow)),
    quiet(redeem(b, one)),
    quiet({ type: "thread.settle", commandId: nextId("settle"), threadId: b }),
    step("submit brings a settled thread back", submit(b, one, m(1), "Are you there?")),
    step(
      "submit accepts files up to the waiting total",
      submit(b, one, m(2), "Big files", [
        image("big-one", 10 * 1024 * 1024),
        image("big-two", 10 * 1024 * 1024),
      ]),
    ),
    step(
      "submit refuses files past the waiting total",
      submit(b, one, m(3), "Another", [image("big-three", 1)]),
    ),
    step("submit without files ignores the waiting total", submit(b, one, m(4), "Text only")),
  ]);

  const c = ThreadId.make("thread:guest-expired");
  const expired = yield* walk(c, [
    quiet(open(c, one, yield* inHours(-1))),
    step("redeem refuses an expired link", redeem(c, one)),
  ]);

  const d = ThreadId.make("thread:guest-archived");
  const archived = yield* walk(d, [
    quiet({ type: "thread.archive", commandId: nextId("archive"), threadId: d }),
    step("open refuses an archived thread", open(d, one, tomorrow)),
    step("close on an archived thread with no share", close(d)),
  ]);

  const e = ThreadId.make("thread:guest-deleted");
  const deleted = yield* walk(e, [
    quiet({ type: "thread.delete", commandId: nextId("delete"), threadId: e }),
    step("close refuses a deleted thread", close(e)),
  ]);

  const f = ThreadId.make("thread:guest-trimmed");
  const resolved = [];
  for (let n = 1; n <= 21; n += 1) {
    resolved.push(quiet(submit(f, one, m(n), `Message ${n}`)));
    resolved.push(quiet(dismiss(f, m(n))));
  }
  const trimmed = yield* walk(f, [
    quiet(open(f, one, tomorrow)),
    quiet(redeem(f, one)),
    ...resolved,
    step("submit keeps only the newest resolved messages", submit(f, one, m(22), "Newest")),
  ]);

  return [...lifecycle, ...settled, ...expired, ...archived, ...deleted, ...trimmed];
});

const captured = await Effect.runPromise(cases.pipe(Effect.provide(layer), Effect.scoped));
const out = process.argv[2];
if (out === undefined) console.log(JSON.stringify(captured, null, 2));
else writeFileSync(resolve(out), `${JSON.stringify(captured, null, 2)}\n`);
