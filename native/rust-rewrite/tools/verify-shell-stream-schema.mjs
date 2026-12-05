import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import { OrchestrationV2RpcSchemas } from "../../../packages/contracts/src/orchestrationV2.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { inputs, items } = JSON.parse(readFileSync(0, "utf8"));
const decode = (schema, value) => Schema.decodeUnknownSync(Schema.toCodecJson(schema))(value);
for (const input of inputs) decode(OrchestrationV2RpcSchemas.subscribeShell.input, input);
for (const item of items) decode(OrchestrationV2RpcSchemas.subscribeShell.output, item);
console.log("Original TypeScript schemas accepted shell stream options and items.");
