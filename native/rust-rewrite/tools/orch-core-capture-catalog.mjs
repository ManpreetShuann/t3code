// Capture the chat engine's closed enumerations from the original schemas, so
// the Rust side never hand-maintains a parallel list.
//
// The engine's correctness rests on five closed sets: the commands a client may
// send, the commands only the server issues, the domain events the log holds,
// the turn items a transcript holds, and the effects the outbox runs. Each one
// is a `Schema.Union` in the original. This script walks those unions' ASTs and
// writes one TSV per set, which `services/orch_engine` includes and
// `tests/orch_core.rs` checks its Rust enums against. A contract that grows a
// variant therefore fails a Rust test that names it, instead of passing
// silently.
//
// Dependencies live in the checkout's node_modules, so run this from
// `packages/contracts`:
//
//   node --experimental-strip-types --no-warnings \
//     native/rust-rewrite/tools/orch-core-capture-catalog.mjs \
//     native/rust-rewrite/server/src/services/orch_engine
//
// The TSV columns are `type<TAB>field:flag,field:flag,...`, where the flag is
// `req` for a required field and `opt` for an optional one. `type` itself is
// left out of the field list: it is the discriminant.
import assert from "node:assert/strict";
import { readFileSync, writeFileSync } from "node:fs";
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
const outDir = resolve(process.argv[2] ?? fileURLToPath(new URL("../server/src/services/orch_engine", import.meta.url)));

const orchestrationV2 = await import(pathToFileURL(`${contracts}/src/orchestrationV2.ts`).href);
const contractsIndex = await import(pathToFileURL(`${contracts}/src/index.ts`).href);

/** One union member's discriminant, as `Schema.Literal("x")` on `type`. */
function discriminant(member) {
  const property = member.propertySignatures?.find((signature) => signature.name === "type");
  const type = property?.type;
  if (type?._tag === "Literal") return [String(type.literal)];
  // `Schema.Literals([...])`: one payload shape serving several type strings,
  // which is how the 25 `thread.*` events share `AppThread`.
  if (type?._tag === "Union" && type.types?.every((each) => each._tag === "Literal")) {
    return type.types.map((each) => String(each.literal));
  }
  return [];
}

function fields(member) {
  return (member.propertySignatures ?? [])
    .filter((signature) => signature.name !== "type")
    .map((signature) => `${signature.name}:${signature.type?.context?.isOptional ? "opt" : "req"}`);
}

/**
 * Every `type` string of a union, with the fields that come with it.
 *
 * `shape: "tag"` writes the type string alone. A domain event's fields are the
 * same base plus `payload` in all 50 members, so writing them 50 times would
 * bury the one thing the file is for; the caller asserts the invariant instead.
 */
function catalog(union, label, shape = "fields") {
  assert.equal(union?.ast?._tag, "Union", `${label} is a union`);
  const rows = [];
  for (const member of union.ast.types) {
    const names = discriminant(member);
    assert.ok(names.length > 0, `${label} member has a literal \`type\``);
    const columns = fields(member).join(",");
    for (const name of names) rows.push(shape === "tag" ? name : `${name}\t${columns}`);
  }
  return rows;
}

/** Asserts every member of a union carries exactly these fields. */
function assertUniformFields(union, label, expected) {
  for (const member of union.ast.types) {
    assert.deepEqual(
      fields(member).toSorted(),
      expected.toSorted(),
      `${label}: ${discriminant(member).join("/")} does not carry the base fields plus a payload`,
    );
  }
}

/**
 * `OrchestrationV2InternalCommand` and the effect request union live in files
 * that pull in the server's Effect runtime, which this script will not load.
 * Both are plain `Schema.Union([Schema.Struct({ type: Schema.Literal(...)`
 * declarations, so read the declaration's own text instead. `depth` tracks
 * bracket nesting so a nested union's literals (a dispatch mode, a title
 * regeneration kind) are not mistaken for members: a member's own fields sit
 * exactly two brackets inside the union's, and nothing deeper is read.
 */
function catalogFromSource(path, declaration, label) {
  // A doc comment can hold `word: ` and a comment bracket can unbalance the
  // depth count, so neither is parsed.
  const source = readFileSync(path, "utf8")
    .replaceAll(/\/\*[\s\S]*?\*\//g, "")
    .replaceAll(/\/\/[^\n]*/g, "");
  const start = source.indexOf(declaration);
  assert.ok(start >= 0, `${label}: found \`${declaration}\``);
  // `Schema.Union([` already opened two brackets.
  const outer = [...declaration].filter((character) => "([{".includes(character)).length;
  let depth = outer;
  const rows = [];
  let member = null;
  for (let at = start + declaration.length; at < source.length; at += 1) {
    const character = source[at];
    if (character === "(" || character === "[" || character === "{") depth += 1;
    if (character === ")" || character === "]" || character === "}") {
      depth -= 1;
      if (depth < outer) break;
      if (depth === outer && member) {
        rows.push(`${member.type}\t${member.fields.join(",")}`);
        member = null;
      }
      continue;
    }
    if (depth !== outer + 2) continue;
    const rest = source.slice(at);
    const spread = /^\.\.\.([A-Za-z][A-Za-z0-9_]*)\.fields/.exec(rest);
    if (spread && member) {
      const struct = contractsIndex[spread[1]];
      assert.ok(struct?.ast, `${label}: \`${spread[1]}\` is an exported struct`);
      member.fields.push(...fields(struct.ast));
      at += spread[0].length - 1;
      continue;
    }
    const literal = /^type: Schema\.Literal\("([^"]+)"\)/.exec(rest);
    if (literal) {
      member = { type: literal[1], fields: [] };
      // Step past the name only, so every bracket is still counted.
      at += "type".length - 1;
      continue;
    }
    const field = /^([A-Za-z][A-Za-z0-9_]*): (Schema\.optional(?:Key)?\()?/.exec(rest);
    if (field && member && source[at - 1] !== ".") {
      member.fields.push(`${field[1]}:${field[2] ? "opt" : "req"}`);
      at += field[1].length - 1;
    }
  }
  assert.equal(member, null, `${label}: every member closed`);
  return rows;
}

const outbox = `${repo}/apps/server/src/orchestration-v2/EffectOutbox.ts`;
const adapter = `${repo}/packages/provider-core/src/server/ProviderAdapter.ts`;

/** The two `satisfies` arrays that split the effects at a process loss. */
function effectSplit() {
  const source = readFileSync(outbox, "utf8");
  const names = (constant) => {
    const body = new RegExp(`${constant} = \\[([^\\]]*)\\]`, "s").exec(source);
    assert.ok(body, `found ${constant}`);
    return [...body[1].matchAll(/"([^"]+)"/g)].map((match) => match[1]);
  };
  return {
    replaySafe: names("REPLAY_SAFE_EFFECT_TYPES_AFTER_PROCESS_LOSS"),
    processBound: names("PROCESS_BOUND_EFFECT_TYPES"),
  };
}

/** The six catalogs, derived from the original schemas. */
export function catalogs() {
  const sets = {
    "commands-client.tsv": catalog(orchestrationV2.OrchestrationV2Command, "OrchestrationV2Command"),
    "commands-internal.tsv": catalogFromSource(
      `${contracts}/src/orchestrationV2.ts`,
      "const OrchestrationV2InternalCommand = Schema.Union([",
      "OrchestrationV2InternalCommand",
    ),
    "events.tsv": catalog(
      orchestrationV2.OrchestrationV2DomainEvent,
      "OrchestrationV2DomainEvent",
      "tag",
    ),
    "turn-items.tsv": catalog(orchestrationV2.OrchestrationV2TurnItem, "OrchestrationV2TurnItem"),
    "effects.tsv": catalogFromSource(outbox, "export const OrchestrationEffectRequestV2 = Schema.Union([", "OrchestrationEffectRequestV2"),
    "adapter-events.tsv": catalogFromSource(adapter, "export const ProviderAdapterV2Event = Schema.Union([", "ProviderAdapterV2Event"),
  };

  // `events.tsv` carries the type strings alone, so this is what says the shape
  // behind them has not changed. `EventBase` is not exported, so its field list
  // is written out; a field added or dropped there fails here and the Rust
  // `EventBase` is corrected with it.
  assertUniformFields(orchestrationV2.OrchestrationV2DomainEvent, "OrchestrationV2DomainEvent", [
    "id:req",
    "threadId:req",
    "runId:opt",
    "nodeId:opt",
    "driver:opt",
    "providerInstanceId:opt",
    "rawEventId:opt",
    "occurredAt:req",
    "payload:req",
  ]);

  const { replaySafe, processBound } = effectSplit();
  const effectTypes = sets["effects.tsv"].map((row) => row.split("\t")[0]);
  for (const name of [...replaySafe, ...processBound]) {
    assert.ok(effectTypes.includes(name), `${name} is an effect request type`);
  }
  assert.equal(
    new Set([...replaySafe, ...processBound]).size,
    effectTypes.length,
    "every effect request is either replay-safe or process-bound",
  );
  sets["effects.tsv"] = sets["effects.tsv"].map((row) => {
    const [type, columns] = row.split("\t");
    return `${type}\t${replaySafe.includes(type) ? "replay-safe" : "process-bound"}\t${columns}`;
  });

  for (const [name, rows] of Object.entries(sets)) {
    assert.ok(rows.length > 0, `${name} has rows`);
  }
  return sets;
}

export const CATALOG_HEADER =
  "# Generated by native/rust-rewrite/tools/orch-core-capture-catalog.mjs. Do not edit.";

// Only writing is conditional: `verify-orch-core.mjs` imports `catalogs` and
// compares the result with the committed files, so the two scripts cannot
// derive the catalogs differently.
if (process.argv[1] === fileURLToPath(import.meta.url)) {
  for (const [name, rows] of Object.entries(catalogs())) {
    writeFileSync(`${outDir}/${name}`, `${CATALOG_HEADER}\n${rows.join("\n")}\n`);
    console.log(`${name}: ${rows.length} rows`);
  }
}
