// Pin the `providers` fixture `tests/provider_snapshots.rs` writes to the original's
// `ServerProvider` contract: every row must decode and encode back unchanged.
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
const { ServerProvider, ServerProviderUpdatedPayload } = await import(pathToFileURL(`${contracts}/src/server.ts`).href);

const rows = JSON.parse(
  readFileSync(new URL("../server/fixtures/acp-provider-snapshot-wire.json", import.meta.url), "utf8"),
);
const codec = Schema.toCodecJson(ServerProvider);
for (const row of rows) {
  const decoded = Schema.decodeUnknownSync(codec, { onExcessProperty: "error" })(row);
  assert.deepEqual(Schema.encodeSync(codec)(decoded), row, row.instanceId);
}
const payload = Schema.toCodecJson(ServerProviderUpdatedPayload);
Schema.decodeUnknownSync(payload)({ providers: rows });
console.log(`Checked ${rows.length} provider snapshots against the original ServerProvider codec.`);
