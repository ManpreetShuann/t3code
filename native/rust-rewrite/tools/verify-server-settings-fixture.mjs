import { deepStrictEqual } from "node:assert";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
const contractsDir = process.env.T3_CONTRACTS_DIR ?? new URL("../../../packages/contracts", import.meta.url).pathname;
const { ServerSettings } = await import(pathToFileURL(`${contractsDir}/src/settings.ts`).href);

const require = createRequire(pathToFileURL(`${contractsDir}/package.json`));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const decode = Schema.decodeUnknownSync(ServerSettings);
const encode = Schema.encodeSync(ServerSettings);
const fixture = new URL("../server/fixtures/read-only-server-settings.json", import.meta.url);

// These are synthetic fixture choices, not user preferences or changes to
// upstream defaults. The fixture does not execute anything or enable a provider.
const expected = encode(decode({
  defaultRuntimeMode: "approval-required",
  enableAgentBrowserAccess: false,
  enablePreviewTunnel: false,
  enableProviderUpdateChecks: false,
  continueThreadsAfterServerUpdate: false,
  keepAwakeWhileAgentsWork: false,
  sidebarAutoSettleAfterDays: null,
  sidebarAutoSettleOnMerge: false,
}));
if (process.argv.includes("--print")) {
  console.log(JSON.stringify(expected, null, 2));
} else {
  const supplied = JSON.parse(readFileSync(fixture, "utf8"));
  deepStrictEqual(supplied, expected);
  deepStrictEqual(encode(decode(supplied)), expected);
  console.log("Original ServerSettings codec matched the read-only Rust fixture.");
}
