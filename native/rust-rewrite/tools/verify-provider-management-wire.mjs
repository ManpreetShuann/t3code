// Checks server/fixtures/provider-management-wire.json against the original
// RPC schemas and error classes. Run from the original's apps/server:
//   cd /home/user/t3code-original/apps/server && \
//   /opt/node22/bin/node <rust-rewrite>/tools/verify-provider-management-wire.mjs
import { deepStrictEqual, strictEqual } from "node:assert";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { pathToFileURL } from "node:url";

const original = process.env.T3_ORIGINAL_DIR ?? "/home/user/t3code-original";
const contractsDir = `${original}/packages/contracts`;
const require = createRequire(pathToFileURL(`${contractsDir}/package.json`));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const Exit = await import(pathToFileURL(require.resolve("effect/Exit")).href);
const { WsRpcGroup } = await import(`${contractsDir}/src/rpc.ts`);
const C = await import(`${contractsDir}/src/index.ts`);
const { OrchestratorProjectionError } = await import(
  `${original}/apps/server/src/orchestration-v2/Orchestrator.ts`
);
const { ProjectionStoreThreadNotFoundError } = await import(
  `${original}/apps/server/src/orchestration-v2/ProjectionStore.ts`
);
const { rpcAuthorizationError } = await import(`${original}/apps/server/src/auth/RpcAuthorization.ts`);

const fixture = JSON.parse(
  readFileSync(new URL("../server/fixtures/provider-management-wire.json", import.meta.url), "utf8"),
);
const rpc = (method) => {
  const found = WsRpcGroup.requests.get(method);
  if (found === undefined) throw new Error(`No RPC ${method}`);
  return found;
};

// The error each reply should be, built from the original's own classes.
const expectedErrors = {
  projectNotFound: new C.AcpRegistryOperationError({
    reason: "project_not_found",
    message: "Project p-missing was not found.",
  }),
  instanceNotFound: new C.AcpRegistryOperationError({
    reason: "instance_not_found",
    message: "Provider instance ghost was not found.",
  }),
  installUnavailable: new C.ProviderSetupError({
    instanceId: "cursor",
    operation: "install",
    detail: "Installation is not available for this provider instance.",
  }),
  authUnavailable: new C.ProviderSetupError({
    instanceId: "ghost",
    operation: "logout",
    detail: "This provider instance is no longer available.",
  }),
  resetCreditNotFound: new C.ProviderSetupError({
    instanceId: "ghost",
    operation: "consume-reset-credit",
    detail: "Provider instance not found.",
  }),
  feedbackNoSession: new C.ProviderUploadFeedbackError({
    threadId: "t1",
    cause: "No provider session has run in this thread yet.",
  }),
  feedbackNotRunning: new C.ProviderUploadFeedbackError({
    threadId: "t2",
    cause: "The provider session is no longer running. Send a message first.",
  }),
  feedbackThreadMissing: new C.ProviderUploadFeedbackError({
    threadId: "t-missing",
    cause: new OrchestratorProjectionError({
      threadId: "t-missing",
      cause: new ProjectionStoreThreadNotFoundError({ threadId: "t-missing" }),
    }),
  }),
  scopeDenied: rpcAuthorizationError("providers:manage"),
};

for (const [name, reply] of Object.entries(fixture.replies)) {
  const schemas = rpc(reply.method);
  if ("success" in reply) {
    const codec = schemas.successSchema;
    deepStrictEqual(Schema.encodeSync(codec)(Schema.decodeUnknownSync(codec)(reply.success)), reply.success, name);
    continue;
  }
  const codec = schemas.errorSchema;
  const expected = expectedErrors[name];
  if (expected === undefined) throw new Error(`No original error for ${name}`);
  deepStrictEqual(Schema.encodeSync(codec)(expected), reply.failure, name);
}

for (const { method, payload, valid } of fixture.payloads) {
  const decoded = Schema.decodeUnknownExit(rpc(method).payloadSchema)(payload);
  strictEqual(Exit.isSuccess(decoded), valid, `${method} ${JSON.stringify(payload)}`);
}

console.log(
  `Original codecs matched ${Object.keys(fixture.replies).length} replies and ${fixture.payloads.length} payloads.`,
);
