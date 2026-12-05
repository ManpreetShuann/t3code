import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { ServerConfig, ServerConfigStreamEvent } from "../../../packages/contracts/src/server.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { full, event, omitted } = JSON.parse(readFileSync(0, "utf8"));
const parsed = Schema.decodeUnknownSync(ServerConfig)(full);
const snapshot = Schema.decodeUnknownSync(ServerConfigStreamEvent)(event);
const withoutKeys = Schema.decodeUnknownSync(ServerConfigStreamEvent)(omitted);
const canonical = (value) => Array.isArray(value) ? value.map(canonical)
  : value && typeof value === "object" ? Object.fromEntries(
    Object.keys(value).sort().map((key) => [key, canonical(value[key])]),
  ) : value;
const digest = (rules) => createHash("sha256").update(JSON.stringify(canonical(rules))).digest("hex");
const original = "242b6e5845cbfb0ba5b3ab94383d499c827b7cc84e3dbc6cb85b6024de469d59";
if (digest(parsed.keybindings) !== original || digest(snapshot.config.keybindings) !== original
  || withoutKeys.config.keybindings.length !== 0) {
  throw new Error("The decoded keybindings don't match the pinned original defaults/omission.");
}
console.log("Original TypeScript config and stream schemas retained all 93 ordered default bindings.");
