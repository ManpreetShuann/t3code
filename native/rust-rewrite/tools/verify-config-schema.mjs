import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { readFileSync } from "node:fs";
import { ServerConfigStreamEvent } from "../../../packages/contracts/src/server.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
Schema.decodeUnknownSync(ServerConfigStreamEvent)(JSON.parse(readFileSync(0, "utf8")));
console.log("Original TypeScript schema accepted the Rust config snapshot.");
