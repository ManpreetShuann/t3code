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
import { boundedSnapshotProjection } from "../../../packages/shared/src/orchestrationV2BoundedSnapshot.ts";

const threadId = "launch-check-thread";
const expectedItems = [
  ["migration:v1:turn-item:launch-check-user", "launch-check-user", "user_message", "Does the release open?"],
  ["migration:v1:turn-item:launch-check-assistant", "launch-check-assistant", "assistant_message", "The release opens and shows this thread."],
];
const itemIdentity = (item) => [item.id, item.messageId, item.type, item.text];
function assertProjection(projection) {
  assert.equal(projection.thread.id, threadId);
  assert.equal(projection.thread.title, "Release launch check");
  assert.deepEqual(projection.turnItems.map(itemIdentity), expectedItems);
  assert.deepEqual(projection.visibleTurnItems.map(({ item }) => itemIdentity(item)), expectedItems);
}

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const fromEffect = (module) => import(pathToFileURL(require.resolve(`effect/${module}`)).href);
const [Effect, Option, Stream, Socket] = await Promise.all(
  ["Effect", "Option", "Stream", "socket/Socket"].map(fromEffect),
);
assert.equal(process.argv.length, 3, "Usage: node tools/smoke_original_runtime.mjs /path/to/server");
const state = await mkdtemp(join(tmpdir(), "t3-original-runtime-"));
const nonce = randomBytes(32).toString("hex");
const env = { ...process.env, T3_NATIVE_DESKTOP_BOOTSTRAP: nonce };
for (const key of Object.keys(env)) {
  if (key.startsWith("T3_NATIVE_TEST_") || key === "T3_NATIVE_DESKTOP_READINESS_SECRET") delete env[key];
}
const child = spawn(resolve(process.argv[2]), [
  "--listen", "127.0.0.1:0", "--state-dir", state,
  "--test-thread-fixture", "--test-web-startup",
], { env, stdio: ["ignore", "ignore", "pipe"] });
const exited = once(child, "exit");
exited.catch(() => {});
let stage = "fixture startup";
try {
  const base = await new Promise((accept, reject) => {
    const timer = setTimeout(() => reject(new Error("Fixture did not start")), 5000);
    const fail = () => { clearTimeout(timer); reject(new Error("Fixture exited without an address")); };
    child.once("error", fail);
    child.once("exit", fail);
    child.stderr.setEncoding("utf8");
    let buffer = "";
    child.stderr.on("data", function parse(chunk) {
      buffer = (buffer + chunk).slice(-4096);
      const match = /^Listening on (http:\/\/127\.0\.0\.1:[1-9]\d{0,4}) \(Rust preview, loopback only\)$/m.exec(buffer);
      if (match) {
        clearTimeout(timer);
        child.off("exit", fail);
        child.stderr.off("data", parse);
        child.stderr.resume();
        accept(match[1]);
      }
    });
  });
  stage = "bootstrap exchange";
  const signIn = await fetch(`${base}/api/auth/browser-session`, {
    method: "POST", redirect: "error", signal: AbortSignal.timeout(5000),
    headers: { "Content-Type": "application/json", Origin: base },
    body: JSON.stringify({ credential: nonce }),
  });
  assert.equal(signIn.status, 200);
  const cookie = signIn.headers.getSetCookie()[0]?.split(";", 1)[0];
  assert.ok(cookie, "Fixture did not supply a cookie");
  await signIn.body?.cancel();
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
      assertProjection(bounded.projection);
      assert.equal(bounded.hasMoreHistory, false);
      assert.equal(bounded.historyCursor, null);
      assert.equal(bounded.snapshotSequence, expectedItems.length);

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
        assertProjection(boundedSnapshotProjection(firstItem));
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
      if (target.pathname === `/api/orchestration/threads/${threadId}/bounded`) {
        assert.equal(request.method, "GET");
        request.headers.set("Cookie", cookie);
        request.headers.set("Origin", base);
      }
      return fetch(request);
    })),
    Effect.timeout("10 seconds"),
  );
  await Effect.runPromise(run);
  console.log("Unchanged TypeScript resolver and RPC session passed startup, bounded thread playback, and synchronized reconnect replay against Rust.");
} catch (error) {
  // Bound diagnostics without exposing ephemeral credentials or transport headers.
  console.error(`Original runtime smoke failed at ${stage}: ${error?.name ?? "Error"}.`);
  process.exitCode = 1;
} finally {
  if (child.pid !== undefined && child.exitCode === null && child.signalCode === null) {
    child.kill("SIGKILL");
    await exited.catch(() => {});
  }
  await rm(state, { recursive: true, force: true });
}
