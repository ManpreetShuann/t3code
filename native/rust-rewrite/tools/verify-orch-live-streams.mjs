// Decode every item the services-lane shell and thread streams emit with the
// original codecs. The items come from the Rust test that drives the streams:
//   T3_LIVE_STREAM_CAPTURE=/tmp/live.json cargo test -p t3-native-server \
//     --test orch_live_streams captured_stream_items_for_the_original_codecs
//   T3_CONTRACTS_DIR=<original>/packages/contracts node tools/verify-orch-live-streams.mjs /tmp/live.json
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
const { OrchestrationV2RpcSchemas } = await import(
  pathToFileURL(`${contracts}/src/orchestrationV2.ts`).href
);

const path = process.argv[2] ?? process.env.T3_LIVE_STREAM_CAPTURE;
assert.ok(path, "pass the capture file written by the Rust test");
const capture = JSON.parse(readFileSync(path, "utf8"));
const decode = (schema, value) => Schema.decodeUnknownSync(Schema.toCodecJson(schema), { onExcessProperty: "error" })(value);

const shell = OrchestrationV2RpcSchemas.subscribeShell.output;
const thread = OrchestrationV2RpcSchemas.subscribeThread.output;
const shellKinds = new Set();
const threadKinds = new Set();
for (const item of capture.shell) {
  decode(shell, item);
  shellKinds.add(item.kind);
}
for (const item of capture.thread) {
  decode(thread, item);
  threadKinds.add(item.kind);
}
for (const kind of ["snapshot", "synchronized", "thread.updated", "thread.removed", "snapshot-required"]) {
  assert.ok(shellKinds.has(kind), `the capture has no shell ${kind} item`);
}
for (const kind of ["snapshot", "event", "synchronized"]) {
  assert.ok(threadKinds.has(kind), `the capture has no thread ${kind} item`);
}
console.log(
  `Decoded ${capture.shell.length} shell items (${[...shellKinds].join(", ")}) and ` +
    `${capture.thread.length} thread items (${[...threadKinds].join(", ")}) with the original codecs.`,
);
