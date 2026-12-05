import { deepStrictEqual } from "node:assert";
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { AcpRegistrySettings } from "../../../packages/provider-acp-registry/src/settings.ts";

const require = createRequire(
  new URL("../../../packages/provider-acp-registry/package.json", import.meta.url),
);
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const decode = Schema.decodeUnknownSync(AcpRegistrySettings);
const encode = Schema.encodeSync(AcpRegistrySettings);
const fixture = new URL("../server/fixtures/acp-registry-settings.json", import.meta.url);
const cases = JSON.parse(readFileSync(fixture, "utf8"));
if (!Array.isArray(cases) || cases.length === 0) throw new Error("No ACP cases found.");
const normalized = cases.map(({ input }) => {
  const decoded = decode(input);
  deepStrictEqual(encode(decoded), decoded);
  return { input, expected: decoded };
});
if (process.argv[2] === "--write") {
  writeFileSync(fixture, JSON.stringify(normalized, null, 2) + "\n");
} else {
  deepStrictEqual(normalized, cases);
  console.log(`Original TypeScript decoder and encoder matched ${cases.length} pinned ACP settings cases.`);
}
