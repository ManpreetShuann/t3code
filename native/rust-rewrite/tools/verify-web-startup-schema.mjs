import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

import {
  AuthBrowserSessionResult,
  AuthSessionState,
} from "../../../packages/contracts/src/auth.ts";
import {
  ExecutionEnvironmentDescriptor,
  ORCHESTRATION_PROTOCOL_QUERY_PARAM,
  ORCHESTRATION_PROTOCOL_VERSION,
} from "../../../packages/contracts/src/environment.ts";
import { OrchestrationV2RpcSchemas, OrchestrationV2ShellHttpSnapshot, OrchestrationV2ThreadDetailSnapshot } from "../../../packages/contracts/src/orchestrationV2.ts";
import { WS_METHODS, WsRpcGroup } from "../../../packages/contracts/src/rpc.ts";
import { ServerConfigStreamEvent, ServerLifecycleStreamEvent } from "../../../packages/contracts/src/server.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);

function decode(label, schema, value) {
  try {
    return Schema.decodeUnknownSync(Schema.toCodecJson(schema))(value);
  } catch {
    // Never print authentication or connection payloads on failure.
    throw new Error(`Pinned ${label} codec rejected the startup payload.`);
  }
}

const wire = JSON.parse(readFileSync(0, "utf8"));
const descriptor = decode("discovery", ExecutionEnvironmentDescriptor, wire.descriptor);
const signedOut = decode("signed-out session", AuthSessionState, wire.signedOut);
const bootstrap = decode("browser bootstrap", AuthBrowserSessionResult, wire.bootstrap);
const signedIn = decode("signed-in session", AuthSessionState, wire.signedIn);
const config = decode("config stream", ServerConfigStreamEvent, wire.config);
const shell = decode("shell stream", OrchestrationV2RpcSchemas.subscribeShell.output, wire.shell);
const defaultDescriptor = wire.defaultDescriptor === undefined
  ? undefined
  : decode("default discovery", ExecutionEnvironmentDescriptor, wire.defaultDescriptor);

assert.equal(descriptor.orchestrationProtocolVersion, ORCHESTRATION_PROTOCOL_VERSION);
if (defaultDescriptor !== undefined) {
  assert.equal(defaultDescriptor.orchestrationProtocolVersion, undefined);
}
assert.equal(signedOut.authenticated, false);
assert.ok(signedOut.auth.bootstrapMethods.includes("desktop-bootstrap"));
assert.equal(signedIn.authenticated, true);
assert.ok(signedIn.sessionId);
assert.deepEqual(signedIn.auth.bootstrapMethods, []);
assert.equal(signedOut.auth.sessionCookieName, signedIn.auth.sessionCookieName);
for (const grant of [bootstrap, signedIn]) {
  assert.equal(grant.sessionMethod, "browser-session-cookie");
  assert.deepEqual(grant.scopes, ["orchestration:read"]);
  assert.deepEqual(grant.permissions, ["orchestration:read"]);
}
assert.equal(config.type, "snapshot");
assert.equal(config.config.environment.environmentId, descriptor.environmentId);
assert.equal(config.config.environment.orchestrationProtocolVersion, ORCHESTRATION_PROTOCOL_VERSION);
assert.equal(shell.kind, "snapshot");
if (wire.shellHttp !== undefined) {
  const shellHttp = decode("shell HTTP", OrchestrationV2ShellHttpSnapshot, wire.shellHttp);
  assert.equal(shellHttp.snapshotSequence, shell.snapshot.snapshotSequence);
}
if (wire.threadDetail !== undefined) {
  const detail = decode("thread detail HTTP", OrchestrationV2ThreadDetailSnapshot, wire.threadDetail);
  assert.equal(detail.snapshotSequence, shell.snapshot.snapshotSequence);
  assert.equal(detail.projection.thread.id, "launch-check-thread");
  assert.deepEqual(detail.projection.visibleTurnItems.map((row) => row.sourceItemId),
    detail.projection.turnItems.map((item) => item.id));
}
for (const input of wire.shellInputs ?? []) {
  decode("shell subscription", OrchestrationV2RpcSchemas.subscribeShell.input, input);
}
for (const event of wire.shellEvents ?? []) {
  decode("shell reconnect event", OrchestrationV2RpcSchemas.subscribeShell.output, event);
}
if (wire.lifecycle !== undefined) {
  assert.equal(wire.lifecycle.length, 3);
  for (const event of wire.lifecycle) {
    const welcome = decode("server lifecycle stream", ServerLifecycleStreamEvent, event);
    assert.equal(welcome.type, "welcome");
    assert.equal(welcome.sequence, 1);
    assert.deepEqual(welcome.payload.environment, descriptor);
    assert.equal(welcome.payload.bootstrapThreadId, "launch-check-thread");
  }
  console.log("Pinned TypeScript lifecycle codec accepted welcome and its reconnect replay.");
}
if (wire.settings !== undefined) {
  const rpc = WsRpcGroup.requests.get(WS_METHODS.serverGetSettings);
  assert.ok(rpc);
  assert.deepEqual(decode("get settings request", rpc.payloadSchema, wire.settingsRequest), {});
  const settings = decode("get settings result", rpc.successSchema, wire.settings);
  assert.deepEqual(Schema.encodeSync(Schema.toCodecJson(rpc.successSchema))(settings), wire.settings,
    "Fixture settings must round-trip exactly through the pinned RPC codec.");
  console.log("Pinned TypeScript getSettings request and result codecs accepted the read-only defaults.");
}
console.log("Pinned TypeScript discovery, authentication, config and shell codecs accepted startup.");

// Full client-runtime dependencies are optional here: sparse Rust worktrees
// only install the contract dependencies. Never fabricate a runtime default.
let runtime;
try {
  runtime = await import("../../../packages/client-runtime/src/connection/compatibility.ts");
} catch (error) {
  if (error?.code !== "ERR_MODULE_NOT_FOUND") throw error;
}
if (runtime !== undefined) {
  assert.equal(runtime.orchestrationProtocolCompatibilityError(descriptor), null);
  if (defaultDescriptor !== undefined) {
    assert.equal(runtime.orchestrationProtocolCompatibilityError(defaultDescriptor)?.reason, "unsupported");
  }
  const url = new URL(runtime.appendOrchestrationProtocol("ws://127.0.0.1:43831/ws"));
  assert.equal(url.searchParams.get(ORCHESTRATION_PROTOCOL_QUERY_PARAM), String(ORCHESTRATION_PROTOCOL_VERSION));
  assert.equal(url.searchParams.has("wsTicket"), false);
  console.log("Pinned client compatibility resolver accepted fixture protocol without a ticket.");
} else {
  console.log("Pinned client resolver not run: original runtime dependencies are not installed.");
}
