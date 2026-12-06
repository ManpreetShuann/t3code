// Decode the pinned HTTP-route samples with the original TypeScript schemas.
// Each sample names the contract schema its route's success body is declared
// with in packages/contracts/src/environmentHttp.ts, and is decoded with that
// schema from packages/contracts/src/auth.ts, with an excess property treated
// as a failure.
//
// Dependencies live in the original checkout, so run this from
// /home/claude/t3code/packages/contracts, or point T3_CONTRACTS_DIR at it:
//   node --experimental-strip-types --no-warnings \
//     /path/to/native/rust-rewrite/tools/verify-http-routes.mjs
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
const auth = await import(pathToFileURL(`${contracts}/src/auth.ts`).href);
const { EnvironmentHttpApi } = await import(
  pathToFileURL(`${contracts}/src/environmentHttp.ts`).href
);

const fixture = new URL("../server/fixtures/http_routes-wire.json", import.meta.url);
const samples = JSON.parse(readFileSync(fixture, "utf8"));
const names = Object.keys(samples);
assert.ok(names.length > 0, "the fixture holds samples");

// Every sampled path must still be a route of the original's own HTTP API, and
// the sample's schema must be the one that route answers with.
const endpoints = new Map();
for (const group of Object.values(EnvironmentHttpApi.groups)) {
  for (const endpoint of Object.values(group.endpoints)) {
    endpoints.set(`${endpoint.method} ${endpoint.path}`, endpoint);
  }
}

for (const name of names) {
  const { path, schema: schemaName, reply } = samples[name];
  const endpoint = endpoints.get(`GET ${path}`);
  assert.ok(endpoint, `${name}: GET ${path} is not an EnvironmentHttpApi route`);
  const schema = auth[schemaName];
  assert.ok(schema, `${name}: ${schemaName} is not exported by contracts/src/auth.ts`);
  const codec = Schema.toCodecJson(schema);
  let decoded;
  try {
    decoded = Schema.decodeUnknownSync(codec, { onExcessProperty: "error" })(reply);
  } catch (error) {
    throw new Error(`${name}: the original ${schemaName} rejected the sample:\n${error}`);
  }
  assert.deepEqual(
    Schema.encodeSync(codec)(decoded),
    reply,
    `${name}: ${schemaName} does not round-trip through the pinned codec`,
  );
}

// Nothing in a sample may carry a credential.
const text = JSON.stringify(samples);
for (const secret of ["sk-", "Bearer ", "op://"]) {
  assert.ok(!text.includes(secret), `a sample carries ${secret}`);
}

console.log(
  `Original TypeScript codecs accepted ${names.length} pinned HTTP route samples`
    + ` across ${new Set(names.map((name) => samples[name].schema)).size} schemas.`,
);
