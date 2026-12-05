import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import {
  OrchestrationV2GetThreadProjectionError,
  OrchestrationV2RpcSchemas,
} from "../../../packages/contracts/src/orchestrationV2.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { input, output, error } = JSON.parse(readFileSync(0, "utf8"));
const { getThreadProjection } = OrchestrationV2RpcSchemas;
const decode = (schema, value) => Schema.decodeUnknownSync(Schema.toCodecJson(schema))(value);
decode(getThreadProjection.input, input);
decode(getThreadProjection.output, output);
decode(OrchestrationV2GetThreadProjectionError, error);
console.log("Original TypeScript schema accepted the projection and typed missing-thread error.");
