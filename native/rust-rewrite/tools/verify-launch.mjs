// Pin the launchThread fixtures to the original contracts: the request and
// reply `tests/orch_launch_thread.rs` pins, and the launch errors captured
// from the original by `capture-launch-errors.mjs`.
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
const { OrchestrationV2ThreadLaunchInput, OrchestrationV2ThreadLaunchResult, OrchestrationV2ThreadLaunchError } =
  await import(pathToFileURL(`${contracts}/src/orchestrationV2.ts`).href);
const read = (name) =>
  JSON.parse(readFileSync(new URL(`../server/fixtures/${name}`, import.meta.url), "utf8"));

function roundTrip(schema, value, label) {
  const codec = Schema.toCodecJson(schema);
  const decoded = Schema.decodeUnknownSync(codec, { onExcessProperty: "error" })(value);
  assert.deepEqual(Schema.encodeSync(codec)(decoded), value, label);
}

const wire = read("launch-thread-wire.json");
roundTrip(OrchestrationV2ThreadLaunchInput, wire.request, "launch request");
// The stored provider thread omits fields the contract defaults on decode
// (`pendingBackgroundTasks`, `contextUsage`, `nativeMetadata`, `goal`), as the
// stored projection does for every read, so the reply is decoded, not round-tripped.
Schema.decodeUnknownSync(Schema.toCodecJson(OrchestrationV2ThreadLaunchResult), {
  onExcessProperty: "error",
})(wire.reply);
const errors = read("launch-errors-capture.json");
for (const row of errors) roundTrip(OrchestrationV2ThreadLaunchError, row.wire, row.label);
console.log(`Checked the launch request, reply and ${errors.length} launch errors against the original codecs.`);
