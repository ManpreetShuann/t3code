import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import {
  OrchestrationV2DispatchCommandError,
  OrchestrationV2RpcSchemas,
} from "../../../packages/contracts/src/orchestrationV2.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { input, output, error, events } = JSON.parse(readFileSync(0, "utf8"));
const { dispatchCommand, subscribeThread } = OrchestrationV2RpcSchemas;
const decode = (schema, value) => Schema.decodeUnknownSync(Schema.toCodecJson(schema))(value);
decode(dispatchCommand.input, input);
decode(dispatchCommand.output, output);
decode(OrchestrationV2DispatchCommandError, error);
const decoded = decode(Schema.Array(subscribeThread.output), events);
if (decoded.some((item) => item.kind === "unknown-event")) {
  throw new Error("The original TypeScript schema did not recognize a replayed test event.");
}
console.log("Original TypeScript schema accepted the fixture command and replayed test events.");
