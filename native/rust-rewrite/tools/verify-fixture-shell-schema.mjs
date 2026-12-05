import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import { OrchestrationV2ShellHttpSnapshot } from "../../../packages/contracts/src/orchestrationV2.ts";
import { EnvironmentAuthInvalidError } from "../../../packages/contracts/src/environmentHttp.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { snapshot, trimmed, unsigned } = JSON.parse(readFileSync(0, "utf8"));
const decode = (schema, value) => Schema.decodeUnknownSync(Schema.toCodecJson(schema))(value);
decode(OrchestrationV2ShellHttpSnapshot, snapshot);
decode(OrchestrationV2ShellHttpSnapshot, trimmed);
decode(EnvironmentAuthInvalidError, unsigned);
console.log("Original TypeScript schemas accepted the fixture shell snapshots and typed auth error.");
