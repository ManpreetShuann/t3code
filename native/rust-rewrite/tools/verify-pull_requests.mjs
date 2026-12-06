#!/usr/bin/env node
// Decodes every pinned change-request reply with the original TypeScript schema it names, so the
// Rust port's wire shape is checked against the contracts the real client decodes with rather
// than against a copy of them.
//
//   node tools/verify-pull_requests.mjs [--contracts <path to packages/contracts>]
//
// The contracts package is imported straight from its TypeScript source, which Node strips types
// from, and `effect` is resolved from that package's own install, so nothing is built or copied.

import { createRequire } from "node:module";
import { readFile } from "node:fs/promises";
import path from "node:path";
import process from "node:process";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const fixtures = path.join(here, "..", "server", "fixtures");
const FILES = ["reads", "git", "errors"];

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
  const schemaModule = await import(
    pathToFileURL(require.resolve("effect/Schema")).href
  );
  const sources = [
    "pullRequest.ts",
    "pullRequestReviewGuide.ts",
    "git.ts",
    "auth.ts",
    "baseSchemas.ts",
  ];
  const schemas = new Map();
  for (const source of sources) {
    const module = await import(pathToFileURL(path.join(root, "src", source)).href);
    for (const [name, value] of Object.entries(module)) {
      if (!schemas.has(name)) schemas.set(name, value);
    }
  }
  return { Schema: schemaModule, schemas };
}

function decoder(Schema, schemas, name) {
  // A name ending in `[]` pins a stream's chunks: each element decodes on its own.
  const many = name.endsWith("[]");
  const bare = many ? name.slice(0, -2) : name;
  const schema = schemas.get(bare);
  if (!schema) throw new Error(`the contracts export no schema named ${bare}`);
  const decode = Schema.decodeUnknownSync(schema);
  return (reply) => {
    if (!many) return decode(reply);
    if (!Array.isArray(reply)) throw new Error(`${name} expects an array of chunks`);
    reply.forEach((chunk) => decode(chunk));
  };
}

async function main() {
  const root = contractsRoot(process.argv.slice(2));
  const { Schema, schemas } = await load(root);
  let checked = 0;
  const failures = [];
  for (const file of FILES) {
    const where = path.join(fixtures, `pull_requests-${file}.json`);
    const entries = JSON.parse(await readFile(where, "utf8"));
    for (const entry of entries) {
      checked += 1;
      try {
        decoder(Schema, schemas, entry.schema)(entry.reply);
      } catch (error) {
        failures.push(`${file}/${entry.name} (${entry.schema}): ${error?.message ?? error}`);
      }
    }
  }
  if (failures.length > 0) {
    console.error(`${failures.length} of ${checked} pinned replies did not decode:`);
    for (const failure of failures) console.error(`  - ${failure}`);
    process.exitCode = 1;
    return;
  }
  console.log(`${checked} pinned replies decode with the original schemas (${root}).`);
}

await main();
