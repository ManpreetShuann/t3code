// Pin the persisted-auth wire fixtures to the original contracts and the
// original token format. The Rust tests compare the shapes of live responses
// and their own signed tokens with these same fixtures.
//
//   cd /home/user/t3code-original/apps/server
//   T3_CONTRACTS_DIR=/home/user/t3code-original/packages/contracts \
//     /opt/node22/bin/node <this file>
import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const contracts = process.env.T3_CONTRACTS_DIR
  ? resolve(process.env.T3_CONTRACTS_DIR)
  : fileURLToPath(new URL("../../../packages/contracts", import.meta.url));
const serverSrc = process.env.T3_SERVER_SRC_DIR
  ? resolve(process.env.T3_SERVER_SRC_DIR)
  : resolve(contracts, "../../apps/server/src");
const require = createRequire(pathToFileURL(`${contracts}/package.json`));
const Schema = await import(pathToFileURL(require.resolve("effect/Schema")).href);
const auth = await import(pathToFileURL(`${contracts}/src/auth.ts`).href);
const http = await import(pathToFileURL(`${contracts}/src/environmentHttp.ts`).href);
const { base64UrlEncode } = await import(pathToFileURL(`${serverSrc}/auth/utils.ts`).href);
const fixtures = JSON.parse(
  readFileSync(new URL("../server/fixtures/auth-real-wire.json", import.meta.url), "utf8"),
);

function check(schema, value, label) {
  const codec = Schema.toCodecJson(schema);
  const decoded = Schema.decodeUnknownSync(codec, { onExcessProperty: "error" })(value);
  assert.deepEqual(JSON.parse(JSON.stringify(Schema.encodeSync(codec)(decoded))), value, label);
}

const responses = {
  sessionSignedOut: auth.AuthSessionState,
  sessionSignedIn: auth.AuthSessionState,
  browserSession: auth.AuthBrowserSessionResult,
  accessToken: auth.AuthAccessTokenResult,
  pairingCredential: auth.AuthPairingCredentialResult,
  pairingCredentialWithoutLabel: auth.AuthPairingCredentialResult,
  webSocketTicket: auth.AuthWebSocketTicketResult,
  pairingLinkRevoke: http.AuthPairingLinkRevokeResult,
  clientRevoke: http.AuthClientSessionRevokeResult,
  otherClientsRevoke: http.AuthOtherClientSessionsRevokeResult,
};
assert.deepEqual(Object.keys(responses).sort(), Object.keys(fixtures.responses).sort());
for (const [name, schema] of Object.entries(responses)) {
  check(schema, fixtures.responses[name], name);
}

const errors = {
  authMissing: [http.EnvironmentAuthInvalidError, 401],
  authInvalid: [http.EnvironmentAuthInvalidError, 401],
  authDpop: [http.EnvironmentAuthInvalidError, 401],
  scopeRequired: [http.EnvironmentScopeRequiredError, 403],
  scopeNotGranted: [http.EnvironmentRequestInvalidError, 400],
  invalidScope: [http.EnvironmentRequestInvalidError, 400],
  currentSessionRevoke: [http.EnvironmentOperationForbiddenError, 403],
  internal: [http.EnvironmentInternalError, 500],
};
assert.deepEqual(Object.keys(errors).sort(), Object.keys(fixtures.errors).sort());
for (const [name, [schema, status]] of Object.entries(errors)) {
  assert.equal(fixtures.errors[name].status, status, name);
  check(schema, fixtures.errors[name].body, name);
}

// The token is `base64url(JSON claims).base64url(HMAC-SHA256(key, payload))`, as
// `signClaims` in SessionStore.ts builds it, with the claims in schema order.
const key = Buffer.from(fixtures.signingKeyHex, "hex");
const sign = (claims) => {
  const payload = base64UrlEncode(JSON.stringify(claims));
  const signature = createHmac("sha256", key).update(payload).digest("base64url");
  return `${payload}.${signature}`;
};
for (const [name, { claims, token }] of Object.entries(fixtures.signed)) {
  assert.equal(sign(claims), token, name);
}
const { session, websocket, websocketWithoutAudience } = fixtures.signed;
assert.deepEqual(
  Object.keys(session.claims),
  ["v", "kind", "sid", "sub", "scopes", "method", "iat", "exp"],
);
for (const scope of session.claims.scopes) {
  assert.ok(Schema.is(auth.AuthEnvironmentScope)(scope), scope);
}
assert.ok(Schema.is(auth.ServerAuthSessionMethod)(session.claims.method));
assert.deepEqual(Object.keys(websocket.claims), ["v", "kind", "sid", "aud", "iat", "exp"]);
assert.deepEqual(Object.keys(websocketWithoutAudience.claims), ["v", "kind", "sid", "iat", "exp"]);
assert.equal(websocket.claims.exp - websocket.claims.iat, 5 * 60 * 1000);
assert.equal(session.claims.exp - session.claims.iat, 30 * 24 * 60 * 60 * 1000);

// A pairing code is twelve characters of the contracts alphabet.
const code = fixtures.responses.pairingCredential.credential;
assert.equal(code.length, auth.PAIRING_CODE_LENGTH);
assert.ok([...code].every((character) => auth.PAIRING_CODE_ALPHABET.includes(character)));

console.log(
  `Checked ${Object.keys(responses).length} responses, ${Object.keys(errors).length} errors and ${Object.keys(fixtures.signed).length} signed tokens against the original contracts.`,
);
