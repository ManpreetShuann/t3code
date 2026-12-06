#!/usr/bin/env node
// Decodes every pinned Bitbucket sample with the original TypeScript schema of the method that
// answers it, so the two Rust drivers are checked against the contracts the real client decodes
// with rather than against a copy of them.
//
//   node --experimental-strip-types --no-warnings tools/verify-bitbucket.mjs
//     [--contracts <path to packages/contracts>]
//
// Each entry of a fixture names the method (`tag`), what the sample is (`kind`: reply, payload or
// error) and the sample itself (`value`). The check is a round trip through `Schema.toCodecJson`,
// the JSON form the RPC puts on the wire: encode drops a field the contract does not know, so a
// mismatch catches an extra key as well as a missing or mistyped one.

import { deepStrictEqual } from "node:assert";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import path from "node:path";
import process from "node:process";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const fixtures = path.join(here, "..", "server", "fixtures");
const FILES = ["bitbucket-pull_requests.json", "bitbucket-source_control.json"];

// A contracts package whose dependencies are installed, so `effect` resolves from it. A worktree
// of the original usually has none, which is why the installed checkout is tried too.
const CANDIDATES = [
  path.resolve(here, "..", "..", "..", "packages", "contracts"),
  "/home/claude/t3code/packages/contracts",
];

function usable(root) {
  try {
    createRequire(path.join(root, "package.json")).resolve("effect/Schema");
    return true;
  } catch {
    return false;
  }
}

function contractsRoot(argv) {
  const flag = argv.indexOf("--contracts");
  if (flag !== -1 && argv[flag + 1]) return path.resolve(argv[flag + 1]);
  if (process.env.T3_CONTRACTS) return path.resolve(process.env.T3_CONTRACTS);
  const found = CANDIDATES.find((root) => usable(root));
  if (found) return found;
  throw new Error(
    `no contracts package with effect installed was found; tried ${CANDIDATES.join(", ")}. ` +
      "Pass --contracts <path to packages/contracts>.",
  );
}

async function load(root) {
  const require = createRequire(path.join(root, "package.json"));
  const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
  const { WsRpcGroup } = await import(pathToFileURL(path.join(root, "src", "rpc.ts")).href);
  return { Schema, WsRpcGroup };
}

function schemaFor(WsRpcGroup, tag, kind) {
  const rpc = WsRpcGroup.requests.get(tag);
  if (rpc === undefined) throw new Error(`${tag} is not a method of WsRpcGroup`);
  switch (kind) {
    case "reply":
      return rpc.successSchema;
    case "payload":
      return rpc.payloadSchema;
    case "error":
      return rpc.errorSchema;
    default:
      throw new Error(`a sample is a reply, a payload or an error, not ${kind}`);
  }
}

async function main() {
  const root = contractsRoot(process.argv.slice(2));
  const { Schema, WsRpcGroup } = await load(root);
  let checked = 0;
  const failures = [];
  for (const file of FILES) {
    const entries = JSON.parse(await readFile(path.join(fixtures, file), "utf8"));
    for (const entry of entries) {
      checked += 1;
      try {
        const codec = Schema.toCodecJson(schemaFor(WsRpcGroup, entry.tag, entry.kind));
        deepStrictEqual(
          Schema.encodeSync(codec)(Schema.decodeUnknownSync(codec)(entry.value)),
          entry.value,
        );
      } catch (error) {
        failures.push(`${entry.name} (${entry.tag} ${entry.kind}): ${error?.message ?? error}`);
      }
    }
  }
  if (failures.length > 0) {
    console.error(`${failures.length} of ${checked} pinned Bitbucket samples did not decode:`);
    for (const failure of failures) console.error(`  - ${failure}`);
    process.exitCode = 1;
    return;
  }
  console.log(`${checked} pinned Bitbucket samples decode with the original schemas (${root}).`);
}

await main();
