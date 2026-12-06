import { deepStrictEqual, ok } from "node:assert";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { WsRpcGroup } from "../../../packages/contracts/src/rpc.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);

const fixture = (name) =>
  JSON.parse(
    readFileSync(
      new URL(`../server/fixtures/source_control-trackers-${name}.json`, import.meta.url),
      "utf8",
    ),
  );

/**
 * toCodecJson is the canonical JSON form the RPC puts on the wire, so an Option
 * reads as {"_tag":"Some"} here exactly as the server sends it. A field the
 * contract does not know is dropped by encode, so the round trip catches an
 * extra key as well as a missing or mistyped one.
 */
const roundTrip = (schema, value, what) => {
  const codec = Schema.toCodecJson(schema);
  deepStrictEqual(Schema.encodeSync(codec)(Schema.decodeUnknownSync(codec)(value)), value, what);
};

const rpcFor = (tag) => {
  const rpc = WsRpcGroup.requests.get(tag);
  ok(rpc, `${tag} is not a method of WsRpcGroup`);
  return rpc;
};

// One reply of every family the two standalone trackers answer, against the
// success schema of the tag that answers it.
const replies = [
  ["issues.detail", "linear-detail"],
  ["issues.detail", "jira-detail"],
  ["issues.comments", "comments"],
  ["issues.list", "list"],
  ["issues.templates", "templates"],
  ["issues.candidates", "candidates"],
  ["issues.create", "created"],
];
for (const [tag, name] of replies) {
  roundTrip(rpcFor(tag).successSchema, fixture(name), `${tag} reply (${name})`);
  console.log(`Original TypeScript codec matched the ${tag} reply (${name}).`);
}

// The typed refusals, against the error schema of the tag that answers them.
for (const { tag, error } of fixture("refusals")) {
  roundTrip(rpcFor(tag).errorSchema, error, `${tag} refusal`);
  console.log(`Original TypeScript codec matched a ${tag} refusal (${error._tag}).`);
}
