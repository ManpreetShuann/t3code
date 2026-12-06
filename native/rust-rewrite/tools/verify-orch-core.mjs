// Hold ORCH-CORE's types against the original TypeScript, four ways.
//
// 1. The six TSV catalogs `services/orch_engine` includes are regenerated from
//    the original schemas and compared byte for byte with the committed files.
//    That is what makes the Rust closed sets derived rather than transcribed: a
//    command, event, effect, turn item or adapter event added to the contracts
//    fails here, by name.
// 2. The pinned `orchestration.dispatchCommand` payloads and replies are
//    decoded with `WsRpcGroup.requests.get(tag)`'s own payload, success and
//    error schemas, with an excess property treated as a failure, and are
//    re-encoded to check they are exactly what the original would have written.
// 3. The pinned stored events are decoded with `OrchestrationV2StoredEvent`,
//    which is how `commandId: null` and the base's omitted optionals are
//    checked against `Schema.NullOr` and `Schema.optional`.
// 4. Each of the 13 `OrchestratorV2Error` members' `_tag` and declared fields
//    are read out of `Orchestrator.ts` and compared with the rejection wire
//    samples. That file pulls in the server's Effect runtime, so its text is
//    read rather than imported, as `orch-core-capture-catalog.mjs` already does
//    for two unions in the same position.
//
// Dependencies live in the original checkout, so run this from
// `<worktree>/packages/contracts`, or point T3_CONTRACTS_DIR at it:
//   node --experimental-strip-types --no-warnings \
//     /path/to/native/rust-rewrite/tools/verify-orch-core.mjs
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
const repo = resolve(contracts, "../..");
const require = createRequire(pathToFileURL(`${contracts}/package.json`));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { WsRpcGroup } = await import(pathToFileURL(`${contracts}/src/rpc.ts`).href);
const orchestrationV2 = await import(pathToFileURL(`${contracts}/src/orchestrationV2.ts`).href);

const engineDir = new URL("../server/src/services/orch_engine/", import.meta.url);
const fixture = new URL("../server/fixtures/orch-core-wire.json", import.meta.url);

// 1. The catalogs the Rust side includes are still the original's own lists.
const { catalogs, CATALOG_HEADER } = await import(
  new URL("./orch-core-capture-catalog.mjs", import.meta.url).href,
);
const derived = catalogs();
for (const [name, rows] of Object.entries(derived)) {
  const committed = readFileSync(new URL(name, engineDir), "utf8");
  assert.equal(
    committed,
    `${CATALOG_HEADER}\n${rows.join("\n")}\n`,
    `orch_engine/${name} no longer matches the original schemas;`
      + ` rerun tools/orch-core-capture-catalog.mjs and fix what the Rust side reads`,
  );
}
const counts = Object.fromEntries(
  Object.entries(derived).map(([name, rows]) => [name, rows.length]),
);
assert.deepEqual(
  counts,
  {
    "commands-client.tsv": 59,
    "commands-internal.tsv": 21,
    "events.tsv": 50,
    "turn-items.tsv": 27,
    "effects.tsv": 18,
    "adapter-events.tsv": 18,
  },
  "the contract surface changed size",
);

const samples = JSON.parse(readFileSync(fixture, "utf8"));
const names = Object.keys(samples);
assert.ok(names.length > 0, "the fixture holds samples");

function schemaFor(rpc, kind) {
  if (kind === "payload") return rpc.payloadSchema;
  if (kind === "success") return rpc.successSchema;
  return rpc.errorSchema;
}

/** Decodes one value with one schema, then checks it re-encodes unchanged. */
function roundTrip(schema, value, label) {
  const codec = Schema.toCodecJson(schema);
  let decoded;
  try {
    decoded = Schema.decodeUnknownSync(codec, { onExcessProperty: "error" })(value);
  } catch (error) {
    throw new Error(`${label}: the original schema rejected the sample:\n${error}`);
  }
  assert.deepEqual(
    Schema.encodeSync(codec)(decoded),
    value,
    `${label}: the sample does not round-trip through the pinned codec`,
  );
}

// 4. `OrchestratorV2Error`'s members, read out of the original's source.
const orchestrator = `${repo}/apps/server/src/orchestration-v2/Orchestrator.ts`;
function orchestratorErrorFields() {
  const source = readFileSync(orchestrator, "utf8");
  const union = /export const OrchestratorV2Error = Schema\.Union\(\[([^\]]*)\]\)/s.exec(source);
  assert.ok(union, "found OrchestratorV2Error");
  const members = union[1]
    .split(",")
    .map((name) => name.trim())
    .filter((name) => name.length > 0);
  const declared = new Map();
  for (const member of members) {
    const opening = new RegExp(
      `class ${member} extends Schema\\.TaggedError<${member}>\\(\\)\\(\\s*"([^"]+)",\\s*\\{`,
    ).exec(source);
    assert.ok(opening, `found the declaration of ${member}`);
    const tag = opening[1];
    // The body is written one field per line in most members and on one line
    // in others, so walk the brackets rather than matching a layout.
    let depth = 1;
    let at = opening.index + opening[0].length;
    const fields = [];
    for (; at < source.length && depth > 0; at += 1) {
      const character = source[at];
      if ("([{".includes(character)) depth += 1;
      else if (")]}".includes(character)) depth -= 1;
      else if (depth === 1) {
        const field = /^\s*([A-Za-z][A-Za-z0-9_]*):/.exec(source.slice(at));
        if (field) {
          fields.push(field[1]);
          at += field[0].length - 1;
        }
      }
    }
    assert.equal(depth, 0, `${member}: the field list closed`);
    // `cause` is `Schema.Defect()`, an arbitrary unserialized value, so it is
    // not on the wire and the Rust side leaves it out.
    declared.set(tag, fields.filter((field) => field !== "cause").toSorted());
  }
  return declared;
}

const declaredErrors = orchestratorErrorFields();
assert.equal(declaredErrors.size, 13, "OrchestratorV2Error has 13 members");

let checked = 0;
for (const name of names) {
  const { method, schema, kind, reply } = samples[name];
  if (method) {
    const rpc = WsRpcGroup.requests.get(method);
    assert.ok(rpc, `${name}: ${method} is not a WsRpcGroup method`);
    assert.ok(
      kind === "payload" || kind === "success" || kind === "error",
      `${name}: unknown kind ${kind}`,
    );
    roundTrip(schemaFor(rpc, kind), reply, `${name} (${method} ${kind})`);
    checked += 1;
    continue;
  }
  if (schema === "OrchestrationV2StoredEvent") {
    for (const [at, stored] of reply.entries()) {
      roundTrip(orchestrationV2.OrchestrationV2StoredEvent, stored, `${name}[${at}]`);
      checked += 1;
    }
    continue;
  }
  if (schema === "OrchestratorV2Error") {
    const seen = new Set();
    for (const [at, error] of reply.entries()) {
      const fields = declaredErrors.get(error._tag);
      assert.ok(fields, `${name}[${at}]: ${error._tag} is not an OrchestratorV2Error member`);
      assert.deepEqual(
        Object.keys(error)
          .filter((key) => key !== "_tag")
          .toSorted(),
        fields,
        `${name}[${at}]: ${error._tag} does not carry the original's declared fields`,
      );
      seen.add(error._tag);
      checked += 1;
    }
    assert.deepEqual(
      [...seen].toSorted(),
      [...declaredErrors.keys()].toSorted(),
      `${name}: one sample per OrchestratorV2Error member`,
    );
    continue;
  }
  throw new Error(`${name}: no method and no known schema`);
}

// Nothing in a sample may carry a credential or a user's own label.
const text = JSON.stringify(samples);
for (const secret of ["sk-", "op://Vault/Item", "1Password", "Bearer "]) {
  assert.ok(!text.includes(secret), `a sample carries ${secret}`);
}

console.log(
  `Original TypeScript accepted ${checked} pinned orch-core samples,`
    + ` and the ${Object.keys(derived).length} catalogs still match the contract schemas.`,
);
