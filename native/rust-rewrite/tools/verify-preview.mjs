// Decodes the pinned preview wire fixture with the original TypeScript
// schemas, so the Rust family's payload decoders and replies stay in step with
// `packages/contracts`.
//
// `server/fixtures/preview-wire.json` is generated from live dispatch output by
// the `the_pinned_wire_fixture_matches_live_replies` test, which fails when the
// committed file drifts from the code. This script is the other half: it proves
// the originals accept what that test recorded.
//
//   cd packages/contracts && node --experimental-strip-types --no-warnings \
//     ../../native/rust-rewrite/tools/verify-preview.mjs
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { DiscoveredLocalServerList, PreviewEvent } from "../../../packages/contracts/src/preview.ts";
import { WsRpcGroup } from "../../../packages/contracts/src/rpc.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);

// A streaming Rpc's `successSchema` is an opaque `Declaration` with no type
// parameters, so the item schema cannot be unwrapped from the request the way
// the nine request/response methods' can. These are the schemas the three
// stream Rpcs are built from, imported from the contract itself.
const STREAM_ITEMS = {
  subscribePreviewEvents: PreviewEvent,
  subscribeHtmlPreviewTheme: Schema.Literal(true),
  subscribeDiscoveredLocalServers: DiscoveredLocalServerList,
};

const TAGS = [
  "preview.open",
  "preview.resize",
  "preview.adjust",
  "preview.close",
  "preview.list",
  "preview.clearProfile",
  "preview.reportProfiles",
  "preview.reportStatus",
  "preview.stopLocalServer",
  "subscribePreviewEvents",
  "subscribeHtmlPreviewTheme",
  "subscribeDiscoveredLocalServers",
];

const fixture = JSON.parse(
  readFileSync(new URL("../server/fixtures/preview-wire.json", import.meta.url), "utf8"),
);

/** Refuses an excess property, so a reply cannot carry a key the original lacks. */
const decode = (schema, value, what) => {
  try {
    Schema.decodeUnknownSync(Schema.toCodecJson(schema), { onExcessProperty: "error" })(value);
  } catch (cause) {
    throw new Error(`${what} was rejected: ${cause.message}`, { cause });
  }
};

let decoded = 0;
for (const tag of TAGS) {
  const rpc = WsRpcGroup.requests.get(tag);
  if (rpc === undefined) throw new Error(`${tag} is not a WebSocket RPC method`);
  const samples = fixture[tag];
  if (samples === undefined) throw new Error(`${tag} has no pinned samples`);

  for (const payload of samples.payloads ?? []) {
    decode(rpc.payloadSchema, payload, `a ${tag} payload`);
    decoded += 1;
  }
  const success = STREAM_ITEMS[tag] ?? rpc.successSchema;
  for (const value of samples.success ?? []) {
    decode(success, value, `a ${tag} success`);
    decoded += 1;
  }
  for (const value of samples.error ?? []) {
    decode(rpc.errorSchema, value, `a ${tag} error`);
    decoded += 1;
  }
  // Every method answers at least one way; only a method whose sole reply is a
  // refusal we never provoke would be missing both.
  if ((samples.success ?? []).length + (samples.error ?? []).length === 0) {
    throw new Error(`${tag} pinned no reply`);
  }
}

console.log(
  `Original TypeScript schemas accepted ${decoded} pinned preview payloads and replies across ${TAGS.length} methods.`,
);
