import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import {
  OrchestrationV2GetThreadProjectionError,
  OrchestrationV2RpcSchemas,
} from "../../../packages/contracts/src/orchestrationV2.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { input, values, error } = JSON.parse(readFileSync(0, "utf8"));
const { subscribeThread } = OrchestrationV2RpcSchemas;
Schema.decodeUnknownSync(Schema.toCodecJson(subscribeThread.input))(input);
const decoded = Schema.decodeUnknownSync(Schema.toCodecJson(Schema.Array(subscribeThread.output)))(values);
if (decoded.some((item) => item.kind === "unknown-event")) {
  throw new Error("Synthetic thread emitted an event the original contract did not understand.");
}
if (error) Schema.decodeUnknownSync(Schema.toCodecJson(OrchestrationV2GetThreadProjectionError))(error);
console.log("Original TypeScript schema accepted the Rust synthetic thread payloads.");
