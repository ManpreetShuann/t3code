import { deepStrictEqual } from "node:assert";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { VcsStatusLocalResult } from "../../../packages/contracts/src/git.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const golden = JSON.parse(readFileSync(new URL("../server/fixtures/git-local-status.json", import.meta.url), "utf8"));
const decode = Schema.decodeUnknownSync(VcsStatusLocalResult);
const encode = Schema.encodeSync(VcsStatusLocalResult);
deepStrictEqual(encode(decode(golden)), golden);
console.log("Original TypeScript codec matched the Rust Git local-status fixture.");
