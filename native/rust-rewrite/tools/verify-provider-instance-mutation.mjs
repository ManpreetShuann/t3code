// Pin the `providerInstanceMutation` shapes `tests/services_provider_instance_mutation.rs`
// sends and expects to the original contracts: the `operation`-tagged mutation and the
// `create-provider-instance` ServerSettingsError.
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const contracts = process.env.T3_CONTRACTS_DIR
  ? resolve(process.env.T3_CONTRACTS_DIR)
  : fileURLToPath(new URL("../../../packages/contracts", import.meta.url));
const require = createRequire(pathToFileURL(`${contracts}/package.json`));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const { ProviderInstanceMutation } = await import(pathToFileURL(`${contracts}/src/providerInstance.ts`).href);
const { ServerSettingsError } = await import(pathToFileURL(`${contracts}/src/settings.ts`).href);

const codec = Schema.toCodecJson(ProviderInstanceMutation);
const instance = {
  driver: "acpRegistry",
  displayName: "Atlas",
  enabled: false,
  config: { agentId: "atlas" },
  environment: [{ name: "TOKEN", value: "x", sensitive: false }],
};
for (const mutation of [
  { operation: "create", instanceId: "atlas", instance },
  { operation: "upsert", instanceId: "atlas", instance: { driver: "acpRegistry", enabled: true } },
  { operation: "remove", instanceId: "atlas" },
]) {
  assert.deepEqual(Schema.encodeSync(codec)(Schema.decodeUnknownSync(codec)(mutation)), mutation);
}
for (const bad of [{ type: "create", instanceId: "atlas", instance }, { operation: "rename", instanceId: "a" }]) {
  assert.throws(() => Schema.decodeUnknownSync(codec)(bad));
}
const wire = {
  _tag: "ServerSettingsError",
  settingsPath: "/state/settings.json",
  operation: "create-provider-instance",
  providerInstanceId: "atlas",
};
const errorCodec = Schema.toCodecJson(ServerSettingsError);
assert.deepEqual(Schema.encodeSync(errorCodec)(Schema.decodeUnknownSync(errorCodec)(wire)), wire);
console.log("Checked the provider instance mutation shapes against the original contracts.");
