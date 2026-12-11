// Decode every event `tests/auth_access_stream.rs` captured into
// `server/fixtures/auth-access-wire.json` with the original `AuthAccessStreamEvent` codec,
// and the stream failure with `AuthAccessStreamError`.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const contracts = process.env.T3_CONTRACTS_DIR
  ? resolve(process.env.T3_CONTRACTS_DIR)
  : fileURLToPath(new URL("../../../packages/contracts", import.meta.url));
const require = createRequire(pathToFileURL(`${contracts}/package.json`));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { AuthAccessStreamEvent, AuthAccessStreamError } = await import(
  pathToFileURL(`${contracts}/src/auth.ts`).href
);

const events = JSON.parse(
  readFileSync(new URL("../server/fixtures/auth-access-wire.json", import.meta.url), "utf8"),
);
const codec = Schema.toCodecJson(AuthAccessStreamEvent);
const kinds = new Set();
let revision = 0;
for (const event of events) {
  const decoded = Schema.decodeUnknownSync(codec)(event);
  assert.deepEqual(Schema.encodeSync(codec)(decoded), event);
  assert.ok(event.revision > revision, "revisions rise");
  revision = event.revision;
  kinds.add(event.type);
}
for (const kind of ["snapshot", "pairingLinkUpserted", "pairingLinkRemoved", "clientUpserted", "clientRemoved"]) {
  assert.ok(kinds.has(kind), `the capture holds a ${kind} event`);
}
const error = { _tag: "AuthAccessStreamError", message: "Failed to load the access snapshot." };
const errorCodec = Schema.toCodecJson(AuthAccessStreamError);
assert.deepEqual(Schema.encodeSync(errorCodec)(Schema.decodeUnknownSync(errorCodec)(error)), error);
console.log(`Checked ${events.length} access stream events against the original contracts.`);
