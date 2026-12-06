// Decode the pinned `peer_links` wire samples with the original TypeScript
// schemas: each sample names its RPC method and whether it is a success or an
// error, and is decoded with that method's own schema from `WsRpcGroup`, with
// an excess property treated as a failure.
//
// Dependencies live in the original checkout, so run this from
// /home/claude/t3code/packages/contracts, or point T3_CONTRACTS_DIR at it:
//   node --experimental-strip-types --no-warnings \
//     /path/to/native/rust-rewrite/tools/verify-peer_links.mjs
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

const fixture = new URL("../server/fixtures/peer_links-wire.json", import.meta.url);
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
let invalidPayloadSamples = 0;
for (const name of names) {
  const { method, kind, reply } = samples[name];
  const rpc = WsRpcGroup.requests.get(method);
  assert.ok(rpc, `${name}: ${method} is not a WsRpcGroup method`);
  assert.ok(kind === "success" || kind === "error", `${name}: unknown kind ${kind}`);
  // `RpcInvalidPayload` is the seam's own marker for a payload the RPC
  // framework itself would have rejected before a handler ran, so it belongs
  // to no method's error union and has no schema here to decode it with.
  if (kind === "error" && reply?._tag === "RpcInvalidPayload") {
    assert.deepEqual(Object.keys(reply).sort(), ["_tag", "message", "method", "reason"], name);
    assert.equal(reply.reason, "InvalidPayload", name);
    assert.equal(reply.method, method, name);
    assert.equal(typeof reply.message, "string", name);
    invalidPayloadSamples += 1;
    continue;
  }
  const schema = schemaFor(rpc, kind);
  const codec = Schema.toCodecJson(schema);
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

// Nothing in a sample may carry a credential or a user's own label.
const text = JSON.stringify(samples);
// A link's own token and the pairing code it was made with never travel to a
// client, so neither may appear in a pinned reply.
for (const secret of [
  "sk-",
  "op://Vault/Item",
  "1Password",
  "Bearer ",
  "peer-session-token",
  "TESTPAIR",
]) {
  assert.ok(!text.includes(secret), `a sample carries ${secret}`);
}

console.log(
  `Original TypeScript codecs accepted ${names.length - invalidPayloadSamples} pinned peer_links`
    + ` samples across ${methods.size} methods`
    + `, and ${invalidPayloadSamples} invalid-payload sample(s) were shape-checked.`,
);
