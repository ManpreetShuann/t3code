#!/usr/bin/env node
// Round-trips every pinned GitLab reply through the original TypeScript schema of the tag that
// answers it, so the driver's wire shape is checked against the contracts the real client decodes
// with rather than against a copy of them.
//
//   node tools/verify-gitlab.mjs
//
// The contracts package is imported straight from its TypeScript source, which Node strips types
// from, and `effect` is resolved from that package's own install, so nothing is built or copied.

import { deepStrictEqual, ok } from "node:assert";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";
import { WsRpcGroup } from "../../../packages/contracts/src/rpc.ts";

const require = createRequire(new URL("../../../packages/contracts/package.json", import.meta.url));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);

const fixture = (name) =>
  JSON.parse(readFileSync(new URL(`../server/fixtures/gitlab-${name}.json`, import.meta.url), "utf8"));

/**
 * toCodecJson is the canonical JSON form the RPC puts on the wire, so an Option reads as
 * {"_tag":"Some"} here exactly as the server sends it. A field the contract does not know is
 * dropped by encode, so the round trip catches an extra key as well as a missing or mistyped one.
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

// Every reply the GitLab drivers pin in server/fixtures, against the success schema of the tag
// that answers it.
const replies = [
  ["pullRequests.list", "list"],
  ["pullRequests.listStats", "list-stats"],
  ["pullRequests.filterOptions", "filter-options"],
  ["pullRequests.summary", "summary"],
  ["pullRequests.routingIdentity", "routing-identity"],
  ["pullRequests.detail", "detail"],
  ["pullRequests.checks", "checks"],
  ["pullRequests.activity", "activity"],
  ["pullRequests.changeBreakdown", "change-breakdown"],
  ["pullRequests.threadComments", "thread-comments"],
  ["pullRequests.reviewGuide", "review-guide"],
  ["pullRequests.reviewerCandidates", "reviewer-candidates"],
  ["pullRequests.labelCandidates", "label-candidates"],
  ["sourceControl.lookupRepository", "repository"],
  ["issues.detail", "issue-detail"],
  ["issues.comments", "issue-comments"],
];
for (const [tag, name] of replies) {
  roundTrip(rpcFor(tag).successSchema, fixture(name), `${tag} reply`);
  console.log(`Original TypeScript codec matched the ${tag} reply.`);
}

// The typed refusals, against the error schema of the tag that answers each one.
for (const name of ["refusals", "unavailable"]) {
  for (const { tag, error } of fixture(name)) {
    roundTrip(rpcFor(tag).errorSchema, error, `${tag} refusal`);
    console.log(`Original TypeScript codec matched a ${tag} refusal (${error._tag}).`);
  }
}
