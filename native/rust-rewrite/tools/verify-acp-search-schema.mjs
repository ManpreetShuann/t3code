import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import {
  AcpRegistryOperationError,
  AcpRegistrySearchInput,
  AcpRegistrySearchResult,
} from "../../../packages/contracts/src/acpRegistry.ts";
import { EnvironmentAuthorizationError } from "../../../packages/contracts/src/auth.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { cases, disabled } = JSON.parse(readFileSync(0, "utf8"));
for (const { payload, value } of cases) {
  Schema.decodeUnknownSync(AcpRegistrySearchInput)(payload);
  const decoded = Schema.decodeUnknownSync(AcpRegistrySearchResult)(value);
  if (decoded.agents.length !== value.agents.length) {
    throw new Error("Original decoder dropped synthetic catalog entries.");
  }
}
const failure = Schema.decodeUnknownSync(AcpRegistryOperationError)(disabled);
if (failure.reason !== "registry_unavailable") throw new Error("Unexpected disabled reason.");
Schema.decodeUnknownSync(EnvironmentAuthorizationError)({
  _tag: "EnvironmentAuthorizationError",
  requiredScope: "orchestration:read",
  requiredPermission: "orchestration:read",
  message: "The authenticated token is missing required scope: orchestration:read.",
});
console.log("Original ACP search request, result, disabled and authorization schemas accepted.");
