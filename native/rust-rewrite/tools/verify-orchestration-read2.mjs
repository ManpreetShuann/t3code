// Decode this slice's pinned replies with the original TypeScript schemas. Each sample names its RPC method and whether it
// is a success or an error, and is decoded with that method's own schema from
// `WsRpcGroup`, with an excess property treated as a failure. The samples are
// written by the Rust test `the_pinned_wire_samples_are_what_the_family
// _answers`, so this check reads what the family actually answers.
//
// Dependencies live in the original checkout, so run this from
// /home/claude/t3code/packages/contracts, or point T3_CONTRACTS_DIR at it:
//   node --experimental-strip-types --no-warnings \
//     /path/to/native/rust-rewrite/tools/verify-orchestration-read2.mjs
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

const fixture = new URL("../server/fixtures/orchestration-read2-wire.json", import.meta.url);
const samples = JSON.parse(readFileSync(fixture, "utf8"));
const names = Object.keys(samples);
assert.ok(names.length > 0, "the fixture holds samples");

const methods = new Set();
for (const name of names) {
  const { method, kind, reply } = samples[name];
  const rpc = WsRpcGroup.requests.get(method);
  assert.ok(rpc, `${name}: ${method} is not a WsRpcGroup method`);
  assert.ok(kind === "success" || kind === "error", `${name}: unknown kind ${kind}`);
  // Neither diff is a stream, so the method's schemas sit on the Rpc itself.
  const codec = Schema.toCodecJson(kind === "success" ? rpc.successSchema : rpc.errorSchema);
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

// Every method this slice claims, each with a success and an error sample.
// Adding a tag to the family's METHODS without pinning its reply here fails
// this check.
const CLAIMED = [
  ORCHESTRATION_V2_WS_METHODS.getFullThreadDiff,
  ORCHESTRATION_V2_WS_METHODS.getNativeChildWork,
  ORCHESTRATION_V2_WS_METHODS.getTurnDiff,
  ORCHESTRATION_V2_WS_METHODS.searchThread,
  ORCHESTRATION_V2_WS_METHODS.searchThreads,
];
assert.deepEqual([...methods].sort(), CLAIMED.toSorted(), "a pinned sample per claimed method");
for (const kind of ["success", "error"]) {
  for (const method of CLAIMED) {
    assert.ok(
      names.some((name) => samples[name].method === method && samples[name].kind === kind),
      `${method} has no ${kind} sample`,
    );
  }
}

// Nothing in a sample may carry a credential or the folder a test ran in.
const text = JSON.stringify(samples);
for (const secret of ["sk-", "op://Vault/Item", "1Password", "Bearer ", "/tmp/"]) {
  assert.ok(!text.includes(secret), `a sample carries ${secret}`);
}

console.log(
  `Original TypeScript codecs accepted ${names.length} pinned reply samples` +
    ` across ${methods.size} methods.`,
);
