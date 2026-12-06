// Pin the Stage B thread-command fixtures to the original contracts. The Rust
// tests separately compare their full planned events with these expected values.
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
const { OrchestrationV2Command, OrchestrationV2DomainEvent } = await import(
  pathToFileURL(`${contracts}/src/orchestrationV2.ts`).href
);
const read = (name) => JSON.parse(readFileSync(new URL(`../server/fixtures/${name}`, import.meta.url), "utf8"));
const baseline = read("orchestration-wire.json").threadProjection.reply.thread;

function roundTrip(schema, value, label) {
  const codec = Schema.toCodecJson(schema);
  const decoded = Schema.decodeUnknownSync(codec, {onExcessProperty:"error"})(value);
  assert.deepEqual(Schema.encodeSync(codec)(decoded), value, label);
}

const fixtures = read("orch-thread-wire.json");
for (const row of fixtures) {
  roundTrip(OrchestrationV2Command, row.command, row.label);
  roundTrip(OrchestrationV2DomainEvent, {
    ...row.event,
    payload: { ...baseline, ...row.thread, ...row.event.payload },
  }, row.label);
}
console.log(`Checked ${fixtures.length} thread command / event pairs against the original codecs.`);
