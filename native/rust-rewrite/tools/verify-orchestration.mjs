// Decode the pinned `orchestration.*` wire samples with the original
// TypeScript schemas: each sample names its RPC method and whether it is a
// success or an error, and is decoded with that method's own schema from
// `WsRpcGroup`, with an excess property treated as a failure.
//
// Dependencies live in the original checkout, so run this from
// /home/claude/t3code/packages/contracts, or point T3_CONTRACTS_DIR at it:
//   node --experimental-strip-types --no-warnings \
//     /path/to/native/rust-rewrite/tools/verify-orchestration.mjs
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

function contractsDir() {
  if (process.env.T3_CONTRACTS_DIR) return resolve(process.env.T3_CONTRACTS_DIR);
  const cwd = process.cwd();
  if (cwd.endsWith("/packages/contracts")) return cwd;
  return fileURLToPath(new URL("../../../packages/contracts", import.meta.url));
}

const contracts = contractsDir();
const require = createRequire(pathToFileURL(`${contracts}/package.json`));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { WsRpcGroup } = await import(pathToFileURL(`${contracts}/src/rpc.ts`).href);
const { ORCHESTRATION_V2_WS_METHODS } = await import(
  pathToFileURL(`${contracts}/src/orchestrationV2.ts`).href
);

const fixture = new URL("../server/fixtures/orchestration-wire.json", import.meta.url);
const samples = JSON.parse(readFileSync(fixture, "utf8"));
const names = Object.keys(samples);
assert.ok(names.length > 0, "the fixture holds samples");

// A streaming method keeps its item and failure schemas inside the stream
// declaration, where its own errorSchema is `never`.
const STREAM_MARKER = "~effect/rpc/RpcSchema/StreamSchema";

function schemaFor(rpc, kind) {
  const success = rpc.successSchema;
  if (success?.[STREAM_MARKER] !== undefined) {
    return kind === "success" ? success.success : success.error;
  }
  return kind === "success" ? success : rpc.errorSchema;
}

const methods = new Set();
for (const name of names) {
  const { method, kind, reply } = samples[name];
  const rpc = WsRpcGroup.requests.get(method);
  assert.ok(rpc, `${name}: ${method} is not a WsRpcGroup method`);
  assert.ok(kind === "success" || kind === "error", `${name}: unknown kind ${kind}`);
  const codec = Schema.toCodecJson(schemaFor(rpc, kind));
  let decoded;
  try {
    decoded = Schema.decodeUnknownSync(codec, { onExcessProperty: "error" })(reply);
  } catch (error) {
    throw new Error(`${name}: the original ${method} ${kind} schema rejected the sample:\n${error}`);
  }
  // The sample must also be exactly what the original would have written.
  assert.deepEqual(
    Schema.encodeSync(codec)(decoded),
    reply,
    `${name}: ${method} ${kind} does not round-trip through the pinned codec`,
  );
  methods.add(method);
}

// Every method the Rust family owns has at least one pinned sample. The tags
// of a later wave are listed here so this fails if one is claimed without a
// sample to prove its reply.
const LATER_WAVE = new Set([
  ORCHESTRATION_V2_WS_METHODS.dispatchCommand,
  ORCHESTRATION_V2_WS_METHODS.forceStopThread,
  ORCHESTRATION_V2_WS_METHODS.getFullThreadDiff,
  ORCHESTRATION_V2_WS_METHODS.getNativeChildWork,
  ORCHESTRATION_V2_WS_METHODS.getTurnDiff,
  ORCHESTRATION_V2_WS_METHODS.launchThread,
  ORCHESTRATION_V2_WS_METHODS.searchThread,
  ORCHESTRATION_V2_WS_METHODS.searchThreadStream,
  ORCHESTRATION_V2_WS_METHODS.searchThreads,
  ORCHESTRATION_V2_WS_METHODS.stopWorkflow,
  ORCHESTRATION_V2_WS_METHODS.subscribeCommandOutput,
  ORCHESTRATION_V2_WS_METHODS.subscribePromptSuggestion,
  ORCHESTRATION_V2_WS_METHODS.subscribeShell,
  ORCHESTRATION_V2_WS_METHODS.subscribeThread,
]);
const expected = Object.values(ORCHESTRATION_V2_WS_METHODS).filter(
  (method) => !LATER_WAVE.has(method),
);
assert.deepEqual([...methods].sort(), expected.toSorted(), "a pinned sample per owned method");

// Nothing in a sample may carry a credential or a user's own label.
const text = JSON.stringify(samples);
for (const secret of ["sk-", "op://Vault/Item", "1Password", "Bearer "]) {
  assert.ok(!text.includes(secret), `a sample carries ${secret}`);
}

console.log(
  `Original TypeScript codecs accepted ${names.length} pinned orchestration samples`
    + ` across ${methods.size} methods.`,
);
