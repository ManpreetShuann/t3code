// Exercise the unchanged TypeScript resolver and RPC session on real loopback.
// This is a Node adapter, not a browser, mobile app, or production auth test.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { ORCHESTRATION_V2_WS_METHODS, WS_METHODS } from "../../../packages/contracts/src/index.ts";
import { RemoteEnvironmentAuthorization } from "../../../packages/client-runtime/src/authorization/service.ts";
import { ConnectionCredentialStore } from "../../../packages/client-runtime/src/connection/credentialStore.ts";
import { PrimaryConnectionTarget } from "../../../packages/client-runtime/src/connection/model.ts";
import { ConnectionProfileStore } from "../../../packages/client-runtime/src/connection/profileStore.ts";
import { make as makeResolver } from "../../../packages/client-runtime/src/connection/resolver.ts";
import { fetchRemoteEnvironmentDescriptor } from "../../../packages/client-runtime/src/environment/descriptor.ts";
import { PrimaryEnvironmentAuth, SshEnvironmentGateway } from "../../../packages/client-runtime/src/platform/capabilities.ts";
import { layerRemoteHttpClient } from "../../../packages/client-runtime/src/rpc/http.ts";
import { make as makeSessionFactory } from "../../../packages/client-runtime/src/rpc/session.ts";
import { fetchEnvironmentBoundedThreadSnapshot } from "../../../packages/client-runtime/src/state/boundedThreadSnapshotHttp.ts";
import { fetchEnvironmentThreadHistoryPage } from "../../../packages/client-runtime/src/state/threadHistoryHttp.ts";
import { fetchEnvironmentThreadTranscript } from "../../../packages/client-runtime/src/state/threadTranscriptHttp.ts";
import {
  applyThreadHistoryPage, applyThreadStreamItem, initialThreadStreamState,
} from "../../../packages/client-runtime/src/state/threadStream.ts";
import { boundedSnapshotProjection } from "../../../packages/shared/src/orchestrationV2BoundedSnapshot.ts";

const threadId = "launch-check-thread";
const launchItems = [
  ["migration:v1:turn-item:launch-check-user", "launch-check-user", "user_message", "Does the release open?"],
  ["migration:v1:turn-item:launch-check-assistant", "launch-check-assistant", "assistant_message", "The release opens and shows this thread."],
];
const itemIdentity = (item) => [item.id, item.messageId, item.type, item.text];
function assertProjection(projection, visibleItems, rawItems = visibleItems) {
  assert.equal(projection.thread.id, threadId);
  assert.equal(projection.thread.title, "Release launch check");
  assert.deepEqual(projection.turnItems.map(itemIdentity), rawItems);
  assert.deepEqual(projection.visibleTurnItems.map(({ item }) => itemIdentity(item)), visibleItems);
}

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const fromEffect = (module) => import(pathToFileURL(require.resolve(`effect/${module}`)).href);
const [Effect, Option, Stream, Socket] = await Promise.all(
  ["Effect", "Option", "Stream", "socket/Socket"].map(fromEffect),
);
const [, , serverArg, mode, ...extra] = process.argv;
assert.ok(serverArg && extra.length === 0 && (mode === undefined || mode === "--older-history"),
  "Usage: node tools/smoke_original_runtime.mjs /path/to/server [--older-history]");
const olderHistory = mode === "--older-history";
const seededTurns = olderHistory ? 12 : 0;
const expectedItems = [...launchItems];
for (let i = 0; i < seededTurns; i++) {
  expectedItems.push(
    [`fixture-item:history-user-${i}`, `history-user-${i}`, "user_message", `Prompt ${i}`],
    [`fixture-item:fixture-reply:history-${i}`, `fixture-reply:history-${i}`, "assistant_message", `Fixture reply: Prompt ${i}`],
  );
}
const recentItems = olderHistory ? expectedItems.slice(-20) : expectedItems;
const state = await mkdtemp(join(tmpdir(), "t3-original-runtime-"));
const server = resolve(serverArg);

function startFixture(modeFlag) {
  const nonce = randomBytes(32).toString("hex");
  // The fixture needs its one-use secret and no inherited credentials.
  const env = { T3_NATIVE_DESKTOP_BOOTSTRAP: nonce };
  const child = spawn(server, [
    "--listen", "127.0.0.1:0", "--state-dir", state,
    "--test-thread-fixture", modeFlag,
  ], { env, stdio: ["ignore", "ignore", "pipe"] });
  const exited = once(child, "exit");
  exited.catch(() => {});
  const ready = new Promise((accept, reject) => {
    const timer = setTimeout(() => fail("Fixture did not start"), 5000);
    const cleanup = () => {
      clearTimeout(timer);
      child.off("error", fail);
      child.off("exit", fail);
      child.stderr.off("data", parse);
      child.stderr.resume();
    };
    const fail = () => { cleanup(); reject(new Error("Fixture failed to report a loopback address")); };
    let buffer = "";
    const parse = (chunk) => {
      buffer = (buffer + chunk).slice(-4096);
      const match = /^Listening on (http:\/\/127\.0\.0\.1:[1-9]\d{0,4}) \(Rust preview, loopback only\)$/m.exec(buffer);
      if (match) {
        cleanup();
        accept(match[1]);
      }
    };
    child.once("error", fail);
    child.once("exit", fail);
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", parse);
  });
  return {
    nonce, ready,
    async close() {
      if (child.pid !== undefined && child.exitCode === null && child.signalCode === null) {
        child.kill("SIGKILL");
      }
      if (child.pid !== undefined) await exited.catch(() => {});
    },
  };
}

async function seedOlderHistory() {
  // The original client below only receives a read lease. A separate private
  // fixture process creates this test data and is fully stopped before restart.
  const fixture = startFixture("--test-turn-submit");
  let socket;
  try {
    const base = await fixture.ready;
    const signIn = await fetch(`${base}/api/auth/browser-session`, {
      method: "POST", redirect: "error", signal: AbortSignal.timeout(5000),
      headers: { "Content-Type": "application/json", Origin: base },
      body: JSON.stringify({ credential: fixture.nonce }),
    });
    assert.equal(signIn.status, 200);
    const cookie = signIn.headers.getSetCookie()[0]?.split(";", 1)[0];
    assert.ok(cookie);
    assert.deepEqual((await signIn.json()).scopes, ["orchestration:read", "orchestration:operate"]);
    const ticket = await fetch(`${base}/api/auth/websocket-ticket/rpc`, {
      method: "POST", redirect: "error", signal: AbortSignal.timeout(5000),
      headers: { Cookie: cookie, Origin: base },
    });
    assert.equal(ticket.status, 200);
    const wsUrl = new URL("/ws", base.replace("http:", "ws:"));
    wsUrl.searchParams.set("orchestrationProtocol", "2");
    const oneUse = (await ticket.json()).ticket;
    assert.ok(typeof oneUse === "string" && oneUse.length > 0 && oneUse.length <= 2048);
    wsUrl.searchParams.set("wsTicket", oneUse);
    socket = new WebSocket(wsUrl.href, { headers: { Origin: base } });

    const receive = (name) => new Promise((accept, reject) => {
      const timer = setTimeout(() => finish(false), 4000);
      const finish = (ok, value) => {
        clearTimeout(timer);
        socket.removeEventListener(name, good);
        socket.removeEventListener("error", bad);
        socket.removeEventListener("close", bad);
        if (ok) accept(value);
        else reject(new Error("Could not seed the disposable fixture socket"));
      };
      const good = (event) => finish(true, event);
      const bad = () => finish(false);
      socket.addEventListener(name, good, { once: true });
      socket.addEventListener("error", bad, { once: true });
      socket.addEventListener("close", bad, { once: true });
    });
    await receive("open");
    for (let i = 0; i < seededTurns; i++) {
      const id = `seed-${i}`;
      const reply = receive("message");
      socket.send(JSON.stringify({
        _tag: "Request", id, tag: ORCHESTRATION_V2_WS_METHODS.dispatchCommand,
        payload: {
          threadId, type: "message.dispatch", commandId: `history-${i}`, messageId: `history-user-${i}`,
          createdBy: "user", creationSource: "web", dispatchMode: { type: "start_immediately" },
          attachments: [], text: `Prompt ${i}`,
        },
      }));
      const { data } = await reply;
      assert.ok(typeof data === "string" && data.length <= 4096);
      const result = JSON.parse(data);
      assert.equal(result._tag, "Exit");
      assert.equal(result.requestId, id);
      assert.equal(result.exit._tag, "Success");
      assert.equal(result.exit.value.sequence, launchItems.length + 2 * i + 1);
    }
  } finally {
    socket?.close();
    await fixture.close();
  }
}

let fixture;
let stage = olderHistory ? "disposable older-history seed" : "fixture startup";
try {
  if (olderHistory) await seedOlderHistory();
  stage = "fixture startup";
  fixture = startFixture("--test-web-startup");
  const { nonce } = fixture;
  const base = await fixture.ready;
  stage = "bootstrap exchange";
  const signIn = await fetch(`${base}/api/auth/browser-session`, {
    method: "POST", redirect: "error", signal: AbortSignal.timeout(5000),
    headers: { "Content-Type": "application/json", Origin: base },
    body: JSON.stringify({ credential: nonce }),
  });
  assert.equal(signIn.status, 200);
  const cookie = signIn.headers.getSetCookie()[0]?.split(";", 1)[0];
  assert.ok(cookie, "Fixture did not supply a cookie");
  if (olderHistory) assert.deepEqual((await signIn.json()).scopes, ["orchestration:read"]);
  else await signIn.body?.cancel();
  // Fail closed if the primary-only path reaches a remote auth or persistence service.
  const forbidden = new Proxy({}, { get() { throw new Error("Unexpected non-primary service access"); } });
  const SocketConstructor = (url, protocols) => {
    const target = new URL(url);
    assert.equal(target.origin, base.replace("http:", "ws:"));
    assert.equal(target.pathname, "/ws");
    assert.equal(target.searchParams.get("orchestrationProtocol"), "2");
    assert.equal(target.searchParams.has("wsTicket"), false);
    return new WebSocket(url, { protocols, headers: { Cookie: cookie, Origin: base } });
  };
  const run = Effect.gen(function* () {
    stage = "original descriptor and resolver";
    const descriptor = yield* fetchRemoteEnvironmentDescriptor({ httpBaseUrl: base });
    const target = new PrimaryConnectionTarget({
      environmentId: descriptor.environmentId, label: descriptor.label,
      httpBaseUrl: base, wsBaseUrl: base.replace("http:", "ws:"),
    });
    const resolver = yield* makeResolver;
    const prepared = yield* resolver.prepare({ target, profile: Option.none(), enabled: true });
    assert.equal(prepared.environmentId, descriptor.environmentId);
    assert.equal(prepared.httpAuthorization, null);
    stage = "original session ready and initial config";
    const factory = yield* makeSessionFactory({});
    const connect = (afterSequence) => Effect.scoped(Effect.gen(function* () {
      const session = yield* factory.connect(prepared);
      yield* session.ready;
      const config = yield* session.initialConfig;
      assert.equal(config.environment.environmentId, descriptor.environmentId);
      yield* session.probe;
      stage = "original typed shell and lifecycle RPC";
      const shell = yield* session.client[ORCHESTRATION_V2_WS_METHODS.subscribeShell]({}).pipe(Stream.runHead);
      assert.equal(Option.getOrThrow(shell).kind, "snapshot");
      const lifecycle = yield* session.client[WS_METHODS.subscribeServerLifecycle]({}).pipe(Stream.runHead);
      const welcome = Option.getOrThrow(lifecycle);
      assert.equal(welcome.type, "welcome");
      assert.equal(welcome.payload.bootstrapThreadId, threadId);
      assert.equal(welcome.payload.environment.environmentId, descriptor.environmentId);
      stage = "original bounded thread HTTP";
      const bounded = yield* fetchEnvironmentBoundedThreadSnapshot({
        prepared, threadId, signer: Option.none(),
      });
      assertProjection(bounded.projection, recentItems);
      assert.equal(bounded.hasMoreHistory, olderHistory);
      if (olderHistory) assert.ok(bounded.historyCursor);
      else assert.equal(bounded.historyCursor, null);
      assert.equal(bounded.snapshotSequence, expectedItems.length);

      if (afterSequence === undefined) {
        stage = "original typed conversation context transcript HTTP";
        const transcript = yield* fetchEnvironmentThreadTranscript({
          prepared, threadId, signer: Option.none(),
        });
        assert.equal(transcript.threadId, threadId);
        assert.equal(transcript.title, bounded.projection.thread.title);
        assert.deepEqual(transcript.items.map(({ position, visibility, sourceThreadId, sourceItemId, item }) =>
          [position, visibility, sourceThreadId, sourceItemId, ...itemIdentity(item)]),
          expectedItems.map((item, position) => [position, "local", threadId, item[0], ...item]));
      }
      stage = afterSequence === undefined ? "original thread snapshot RPC" : "original thread reconnect replay RPC";
      const threadStream = session.client[ORCHESTRATION_V2_WS_METHODS.subscribeThread]({
        threadId, ...(afterSequence === undefined ? {} : { afterSequence }),
        requestCompletionMarker: true, acceptBoundedSnapshot: true,
        acceptDeferredWork: true, acceptCompactTurnItems: true,
        acceptDedupedBodies: true, acceptCompactIds: true,
      });
      const [firstItem, end] = yield* threadStream.pipe(Stream.take(2), Stream.runCollect);
      assert.deepEqual(end, { kind: "synchronized" });
      if (afterSequence === undefined) {
        assert.equal(firstItem.kind, "snapshot");
        assert.equal(firstItem.snapshotSequence, bounded.snapshotSequence);
        // Use the same pinned expansion helper as the original thread reducer.
        assertProjection(boundedSnapshotProjection(firstItem), recentItems);
        if (olderHistory) {
          stage = "original older-history HTTP and transcript reducer";
          const initial = applyThreadStreamItem(initialThreadStreamState, firstItem);
          const cursor = initial.historyCursor;
          assert.ok(cursor);
          assert.equal(cursor, bounded.historyCursor);
          assert.equal(initial.sequence, 26);
          assert.equal(initial.partial?.latestLocalTurnOrdinal, 26);
          assertProjection(initial.projection, recentItems);
          const page = yield* fetchEnvironmentThreadHistoryPage({
            prepared, threadId, cursor, signer: Option.none(),
          });
          assert.equal(page.snapshotSequence, initial.sequence);
          assert.equal(page.hasMoreHistory, false);
          assert.equal(page.nextCursor, null);
          const earlierItems = expectedItems.slice(0, -recentItems.length);
          assert.deepEqual(page.items.map(({ item }) => itemIdentity(item)), earlierItems);

          const merged = applyThreadHistoryPage(initial, cursor, page);
          assert.equal(merged.sequence, initial.sequence);
          assert.equal(merged.historyCursor, null);
          // The pinned reducer appends older payloads to its identity map but
          // prepends their rows in the user-visible chronological timeline.
          assertProjection(merged.projection, expectedItems, [...recentItems, ...earlierItems]);
          assert.equal(new Set(merged.projection.turnItems.map(({ id }) => id)).size, expectedItems.length);
          // An already consumed cursor cannot prepend the same page again.
          assert.equal(applyThreadHistoryPage(merged, cursor, page), merged);
        }
      } else {
        assert.equal(firstItem.kind, "event");
        assert.equal(firstItem.sequence, bounded.snapshotSequence);
        assert.equal(firstItem.event.threadId, threadId);
        assert.equal(firstItem.event.type, "turn-item.updated");
        assert.deepEqual(itemIdentity(firstItem.event.payload), expectedItems.at(-1));
      }
      return { welcomeSequence: welcome.sequence, threadSequence: bounded.snapshotSequence };
    }));
    const first = yield* connect();
    const retry = yield* connect(first.threadSequence - 1);
    assert.deepEqual(retry, first);
  }).pipe(
    Effect.provideService(PrimaryEnvironmentAuth, { bearerToken: Effect.succeed(Option.none()) }),
    Effect.provideService(RemoteEnvironmentAuthorization, forbidden),
    Effect.provideService(SshEnvironmentGateway, forbidden),
    Effect.provideService(ConnectionCredentialStore, forbidden),
    Effect.provideService(ConnectionProfileStore, forbidden),
    Effect.provideService(Socket.WebSocketConstructor, SocketConstructor),
    Effect.provide(layerRemoteHttpClient((url, options) => {
      const target = new URL(typeof url === "string" ? url : url.url ?? url.href);
      assert.equal(target.origin, base);
      const request = new Request(url, { ...options, redirect: "error" });
      const threadPath = `/api/orchestration/threads/${threadId}`;
      if (target.pathname === `${threadPath}/bounded` ||
          target.pathname === `${threadPath}/transcript` ||
          (olderHistory && target.pathname === `${threadPath}/history`)) {
        assert.equal(request.method, "GET");
        if (target.pathname.endsWith("/transcript")) {
          assert.equal(request.headers.get("X-T3-Orchestration-Protocol"), "2");
          assert.equal(target.search, "");
        }
        if (target.pathname.endsWith("/history")) {
          assert.equal(target.searchParams.get("compactIds"), "1");
          assert.equal(target.searchParams.get("deferWork"), "1");
          assert.equal(request.headers.get("X-T3-Orchestration-Protocol"), "2");
        }
        request.headers.set("Cookie", cookie);
        request.headers.set("Origin", base);
      }
      return fetch(request);
    })),
    Effect.timeout("10 seconds"),
  );
  await Effect.runPromise(run);
  console.log(olderHistory
    ? "Pinned client loaded 20 recent and six older synthetic items, then merged all 26 exactly once and resumed the thread."
    : "Unchanged TypeScript resolver and RPC session passed startup, bounded thread playback, and synchronized reconnect replay against Rust.");
} catch (error) {
  // Bound diagnostics without exposing ephemeral credentials or transport headers.
  console.error(`Original runtime smoke failed at ${stage}: ${error?.name ?? "Error"}.`);
  process.exitCode = 1;
} finally {
  try {
    await fixture?.close();
  } finally {
    await rm(state, { recursive: true, force: true });
  }
}
