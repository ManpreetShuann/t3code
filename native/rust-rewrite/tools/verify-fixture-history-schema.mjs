import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import {
  OrchestrationV2ThreadBoundedSnapshot,
  OrchestrationV2ThreadHistoryPage,
  OrchestrationV2ThreadStreamItem,
} from "../../../packages/contracts/src/orchestrationV2.ts";
import {
  EnvironmentRequestInvalidError,
  EnvironmentResourceNotFoundError,
} from "../../../packages/contracts/src/environmentHttp.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { snapshot, compact, page, targeted, invalid, missing, stream } =
  JSON.parse(readFileSync(0, "utf8"));
const decode = (schema, value) => Schema.decodeUnknownSync(Schema.toCodecJson(schema))(value);
decode(OrchestrationV2ThreadBoundedSnapshot, snapshot);
decode(OrchestrationV2ThreadBoundedSnapshot, compact);
decode(OrchestrationV2ThreadHistoryPage, page);
decode(OrchestrationV2ThreadHistoryPage, targeted);
decode(OrchestrationV2ThreadStreamItem, stream);
decode(EnvironmentRequestInvalidError, invalid);
decode(EnvironmentResourceNotFoundError, missing);
console.log("Original TypeScript schemas accepted bounded snapshots, cursor pages and typed errors.");
