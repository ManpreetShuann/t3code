import { deepStrictEqual, throws } from "node:assert";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import {
  ClientServerSettingsPatch,
  requiredScopesForServerSettingsPatch,
} from "../../../packages/contracts/src/settings.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const decode = Schema.decodeUnknownSync(ClientServerSettingsPatch);
const encode = Schema.encodeSync(ClientServerSettingsPatch);
const fixture = new URL("../server/fixtures/client-settings-patch.json", import.meta.url);
const { valid, invalid } = JSON.parse(readFileSync(fixture, "utf8"));
for (const input of valid) {
  const decoded = decode(input);
  deepStrictEqual(encode(decoded), input);
  deepStrictEqual(requiredScopesForServerSettingsPatch(decoded), ["settings:write"]);
}
for (const input of invalid) throws(() => decode(input));
console.log(`Original TypeScript matched ${valid.length} valid and ${invalid.length} invalid settings patch cases.`);
