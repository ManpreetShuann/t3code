import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import { ServerConfig, ServerConfigStreamEvent } from "../../../packages/contracts/src/server.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { config, event } = JSON.parse(readFileSync(0, "utf8"));
const decoded = Schema.decodeUnknownSync(ServerConfig)(config);
const decodedEvent = Schema.decodeUnknownSync(ServerConfigStreamEvent)(event);
const orderedIds = (providers) => providers.map((provider) => [provider.instanceId, provider.driver]);
const expected = JSON.stringify([
  ["rust-fixture-codex", "codex"], ["rust-fixture-acp", "acpRegistry"],
]);
if (JSON.stringify(orderedIds(decoded.providers)) !== expected
  || JSON.stringify(orderedIds(decodedEvent.config.providers)) !== expected) {
  throw new Error("The original decoder dropped the synthetic provider row.");
}
console.log("Original schemas retained the public provider fixture in both config shapes.");
