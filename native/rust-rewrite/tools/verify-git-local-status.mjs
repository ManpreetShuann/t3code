import { deepStrictEqual } from "node:assert";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { VcsListRefsResult, VcsStatusLocalResult } from "../../../packages/contracts/src/git.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const fixtures = [
  [VcsStatusLocalResult, "git-local-status.json"],
  [VcsListRefsResult, "git-list-refs.json"],
];
for (const [schema, file] of fixtures) {
  const golden = JSON.parse(readFileSync(new URL("../server/fixtures/" + file, import.meta.url), "utf8"));
  deepStrictEqual(Schema.encodeSync(schema)(Schema.decodeUnknownSync(schema)(golden)), golden);
  console.log(`Original TypeScript codec matched ${file}.`);
}
