// Regenerates the server settings data the Rust settings service pins: the
// encoded defaults and the JSON Schemas it validates settings and client
// patches against. Run from the original checkout's packages/contracts:
//   node <this file> <rust-rewrite>/server/src/services/settings
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const out = process.argv[2];
if (!out) throw new Error("usage: capture-server-settings.mjs <settings directory>");
const contracts = process.cwd();
const require = createRequire(pathToFileURL(join(contracts, "package.json")));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const settings = await import(pathToFileURL(join(contracts, "src/settings.ts")).href);

const schema = (value) => {
  const document = Schema.toJsonSchemaDocument(value);
  if (Object.keys(document.definitions ?? {}).length > 0) {
    throw new Error("settings schema grew $ref definitions; inline them before pinning");
  }
  return document.schema;
};
const write = (name, value, pretty) =>
  writeFileSync(join(out, name), `${JSON.stringify(value, null, pretty ? 2 : undefined)}\n`);

write(
  "default-server-settings.json",
  Schema.encodeSync(Schema.toCodecJson(settings.ServerSettings))(settings.DEFAULT_SERVER_SETTINGS),
  true,
);
write("server-settings.schema.json", schema(settings.ServerSettings), false);
write("client-server-settings-patch.schema.json", schema(settings.ClientServerSettingsPatch), false);
console.log("Captured server settings defaults and schemas.");
