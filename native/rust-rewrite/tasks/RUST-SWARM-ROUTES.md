# RUST-SWARM-ROUTES — plain HTTP routes

- **ID**: RUST-SWARM-ROUTES
- **Branch**: `swarm4/routes`, worktree `/home/claude/w4-routes`
- **Base**: `4c0d3f7d`
- **Slice**: the plain HTTP routes (not WebSocket RPC) the original server serves and the
  Rust server does not.

## Files owned

| File | Role |
| --- | --- |
| `tools/http_route_inventory.py` | the lever: route inventory + gap table |
| `tools/verify-http-routes.mjs` | checks the pinned replies against the original's contracts |
| `server/src/http_routes.rs` | module root + router |
| `server/src/http_routes/assets.rs` | `GET`/`HEAD /api/assets/{*suffix}` |
| `server/src/http_routes/attachment_upload.rs` | `POST /api/attachments/upload/{*token}` |
| `server/src/http_routes/mcp_oauth.rs` | the three `/.well-known/oauth-*` documents |
| `server/src/http_routes/mime.rs` | ported MIME/CSP/Content-Disposition rules |
| `server/src/http_routes/mcp_app_html.rs` | ported MCP-app HTML bootstraps |
| `server/tests/http_routes.rs` | 18 integration tests |
| `server/fixtures/http_routes-wire.json` | 3 pinned discovery replies |

## Shared files changed (every line)

| File | Lines | Change |
| --- | --- | --- |
| `server/src/lib.rs` | +1 | `pub mod http_routes;` after `pub mod git_status;` |
| `server/src/services/server_misc.rs` | 1 word, line 12 | `mod assets;` -> `pub mod assets;` so the route prefix stays single-sourced for the `http_routes` prefix test |
| `server/src/main.rs` | +8, -1 | replaced the lone `axum::serve(...)` call with the merge below |

```rust
    let services = args.workspace_services.is_some();
    let app = router(state).merge(auth_routes(auth));
    // The signed-URL and discovery routes belong to the lane that mints their
    // claims, so they are served with it and not in a fixture mode.
    let app = if services {
        app.merge(t3_native_server::http_routes::routes(state_dir.clone()))
    } else {
        app
    };
    axum::serve(listener, app)
```

No other lane's file was touched. No file under `server/src/auth/` was changed: the routes
ported here are exactly the ones whose authorization in the original is *not* a session or
scope check, so there was nothing to fork (see "Auth" below).

## Step 1 — the inventory

`tools/http_route_inventory.py` walks the original's three registration mechanisms
(declarative `HttpApiEndpoint` groups in `packages/contracts/src/environmentHttp.ts`, raw
`HttpRouter.add` / `HttpLayerRouter` calls across `apps/server/src/**`, and the
`McpServer.layerHttp` mount) and the Rust server's `axum` `Router::route` calls under
`native/rust-rewrite/server/src/**`, resolves path constants and `${...}` template holes,
normalizes `{p}` / `:p` / `*` to one spelling, and prints the gap.

```
$ python3 tools/http_route_inventory.py
...
original routes: 86   rust routes registered: 38   gap: 73
```

Flags: `--repo`, `--format table|markdown`, `--only-gap`.

Before this task the gap was **78**. The committed table below is the current output.

## Step 2 — routes ported (5 of the 78-route gap)

| Method | Path | Original |
| --- | --- | --- |
| GET, HEAD | `/api/assets/{*suffix}` | `apps/server/src/http.ts` (`assetRoute`) |
| POST | `/api/attachments/upload/{*token}` | `apps/server/src/http.ts` (`attachmentUploadRoute`) |
| GET | `/.well-known/oauth-protected-resource` | `environmentHttp.ts` (`mcpOAuth.protectedResource`) |
| GET | `/.well-known/oauth-protected-resource/mcp` | `environmentHttp.ts` (`mcpOAuth.mcpProtectedResource`) |
| GET | `/.well-known/oauth-authorization-server` | `environmentHttp.ts` (`mcpOAuth.authorizationServer`) |

These are the first routes a user of the app hits (every image, file and MCP-app preview in
a thread is an `/api/assets` URL, and every paste or drop of a file is an upload URL), which
is the order the brief asked for.

### What was verified rather than re-implemented

The brief flagged that some of these may already exist under other names. They do, as
*minting* code, not as routes:

- `services/server_misc/assets.rs` already mints `/api/assets/...` URLs (`assets.createUrl`)
  and `attachments.rs` already mints `/api/attachments/upload/...` URLs
  (`attachments.createUploadUrl`), but nothing served either path — the inventory showed both
  as MISSING, and the real binary returned 404 for a freshly minted URL.
- `/api/links/thread/*` and `/api/hooks` exist in the *original* only; the Rust server has
  neither (still MISSING, see skips).
- So the ported handlers reuse the existing minting lane end to end: `ASSET_ROUTE` is built
  from `server_misc::assets::ASSET_ROUTE_PREFIX` (asserted by a unit test), claims are
  verified with the existing `signer`, and paths are resolved with the existing
  `attachments::resolve_path_by_id` / `resolve_relative_path` / `file_extension` helpers.
  The tests mint their URLs through `server_misc::dispatch` so mint and serve are checked
  against each other instead of against my own idea of the token shape.

### Auth

Every ported route enforces the same check the original does:

- `/api/assets/*` and `/api/attachments/upload/*` have **no session check** in the original
  (`apps/server/src/http.ts`): the path *is* the credential. Authorization is an HMAC-SHA256
  signature over base64url claims, verified with the existing `asset-access-signing-key`
  signer, plus the claims' `expiresAt`. The port verifies the signature first, then the
  expiry, then the claim kind, and answers a flat `404 Not Found` for every failure — the
  original's behaviour, which leaks nothing about whether the id exists.
- The three `/.well-known/oauth-*` documents are unauthenticated discovery documents in the
  original (they are what a client reads *before* it has a token).

Nothing in `server/src/auth/` was forked or copied. A route needing a session or scope check
is in the skip list, because reusing those helpers correctly needs the session store that
the auth lane owns.

### Deviations recorded

1. Only the `attachment` member of `AssetClaimsSchema` is served. The other nine claim kinds
   (thread images, tool output, screenshots, ...) answer `404`; their payload stores are not
   in the Rust server yet.
2. The routes are mounted only with `--workspace-services`, because they need the state dir
   and signing key that lane owns. A fixture-mode server still 404s them, as it did before.
3. The asset body is read into memory with a bound rather than streamed. The original streams
   from disk. Observable behaviour (status, headers, bytes, ranges) is identical; peak memory
   for a very large asset is not.
4. One wording difference: an upload body larger than the claim's size answers
   `Body was more than {m} bytes, expected {m}.` where the original names the exact count.
   Reading the exact count would mean buffering past the limit.
5. `DocumentText.ensure`'s text pre-warm on an asset fetch is not ported; it is a cache warm
   with no effect on the reply.

## Skips, with reasons

Grouped; every route is in the table below with its file, and each MISSING row falls under
one of these.

| Routes | Why skipped |
| --- | --- |
| `POST /api/auth/*` (10: websocket tickets, pairing token, pairing-link revoke, client revoke/revoke-others, connect-device approve/revoke), `POST /oauth/token` | the auth lane owns the session store and scope checks; the brief says reuse those helpers, not fork them, and serving these needs new session state, not a new handler |
| `/oauth/mcp/register`, `/authorize`, `/approval`, `/decision`, `POST /oauth/mcp/token`, `/revoke` (6) | OAuth authorization-code machinery: client registry, consent records, code + refresh-token stores. Only the discovery documents were in reach without inventing that store |
| `apps/server/src/guest/http.ts` (10: guest render, item, history, assets, ...) | there is no guest-share store in the Rust server, so these routes could only ever 404 on a real request; porting the handlers without the store would be a fake |
| `apps/server/src/peer/linkThreadHttp.ts` (3) + `/api/peer-link/client-pairing` | needs MCP peer-link client sessions and `ThreadManagementService`, both in the ORCH-CORE lane |
| `POST /api/hooks` (+ scheduled-task webhook ingest) | needs the relay-dedupe table, rate-limit windows, filter and template evaluation and the orchestration run host — a feature, not a route |
| `POST /api/pull-requests/diff` | `pullRequests.diff` is not in the Rust dispatch table; it belongs to the pull_requests lane |
| `/api/projects`, `/api/projects/mutate` | project service not in the Rust server; project lane |
| `POST /api/observability/v1/traces` | needs the OTLP span sink; no trace store exists yet |
| `/api/connect/*`, `/api/t3-connect/*`, `GET /callback` (`cloud/CliTokenManager.ts`) | needs a real cloud account and real credentials — skipped per the brief |
| `speech/stream.ts` (`/api/speech/stream`) and the voice routes | voice/speech explicitly skipped per the brief |
| `preview/PreviewTunnel.ts`, `preview/ServerBrowserStream.ts` (3) | needs the tunnel + CDP browser stream host |
| `device/DeviceHubProxy.ts` | device hub proxy needs a paired device hub |
| `mcp/McpHttpServer.ts` (2: the `/mcp` mount) | the MCP server mount is a whole transport, not a route; provider/MCP lane |
| `GET *` static/dev asset fallback | the Rust server has no bundled web client to serve |

No route in Dot's provider lane (`TASKS.md` RUST-ACP-01) was taken.

## Commands run

| Command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | clean |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo test --workspace` | 855 lib unit tests (6 new) + 18 new integration tests, every suite green |
| `node --experimental-strip-types tools/verify-http-routes.mjs` | 3 pinned replies decode under the original's schemas, round-trip, and are still real `EnvironmentHttpApi` routes; no secrets |
| `python3 tools/http_route_inventory.py` | `original routes: 86   rust routes registered: 38   gap: 73` |
| real binary: `t3-native-server --listen 127.0.0.1:43977 --state-dir ... --workspace-services ...` | discovery document answered `200` with the right JSON; a *minted* asset URL served its bytes with the right headers; `/.well-known/t3/environment` still `200` |

## Test count

24 new tests: 18 in `server/tests/http_routes.rs` (minted-URL round trips, headers, HEAD,
tampered / missing / expired / wrong-kind claims, byte ranges incl. 416 and If-Range,
download disposition with a UTF-8 filename, HTML forced to octet-stream, inline SVG sandbox,
MCP-app bootstraps, video `no-store`, upload -> serve, idempotent re-upload, 409 collision,
size and Content-Length mismatches, both discovery documents, fixture-vs-served) and 6 unit
tests in `http_routes*` (route prefixes, byte-range arithmetic, HTML bootstrap injection).

## Inventory output (committed)

| METHOD | PATH | ORIGINAL FILE | RUST STATUS |
| --- | --- | --- | --- |
| GET | /.well-known/t3/environment | environmentHttp.ts (metadata.descriptor) | served (rust-rewrite/server/src/lib.rs) |
| GET | /api/auth/session | environmentHttp.ts (auth.session) | served (rust-rewrite/server/src/auth.rs) |
| POST | /api/auth/browser-session | environmentHttp.ts (auth.browserSession) | served (rust-rewrite/server/src/auth.rs) |
| POST | /oauth/token | environmentHttp.ts (auth.token) | MISSING |
| POST | /api/auth/websocket-ticket | environmentHttp.ts (auth.webSocketTicket) | MISSING |
| POST | /api/auth/websocket-ticket/:use | environmentHttp.ts (auth.webSocketTicketFor) | MISSING |
| POST | /api/auth/pairing-token | environmentHttp.ts (auth.pairingCredential) | MISSING |
| POST | /api/auth/pairing-links/revoke | environmentHttp.ts (auth.revokePairingLink) | MISSING |
| POST | /api/auth/clients/revoke | environmentHttp.ts (auth.revokeClient) | MISSING |
| POST | /api/auth/connect-devices/approve | environmentHttp.ts (auth.approveConnectDevice) | MISSING |
| POST | /api/auth/connect-devices/revoke | environmentHttp.ts (auth.revokeConnectDevice) | MISSING |
| POST | /api/auth/clients/revoke-others | environmentHttp.ts (auth.revokeOtherClients) | MISSING |
| GET | /.well-known/oauth-protected-resource | environmentHttp.ts (mcpOAuth.protectedResource) | served (rust-rewrite/server/src/http_routes.rs) |
| GET | /.well-known/oauth-protected-resource/mcp | environmentHttp.ts (mcpOAuth.mcpProtectedResource) | served (rust-rewrite/server/src/http_routes.rs) |
| GET | /.well-known/oauth-authorization-server | environmentHttp.ts (mcpOAuth.authorizationServer) | served (rust-rewrite/server/src/http_routes.rs) |
| POST | /oauth/mcp/register | environmentHttp.ts (mcpOAuth.register) | MISSING |
| GET | /oauth/mcp/authorize | environmentHttp.ts (mcpOAuth.authorize) | MISSING |
| POST | /oauth/mcp/approval | environmentHttp.ts (mcpOAuth.approval) | MISSING |
| POST | /oauth/mcp/decision | environmentHttp.ts (mcpOAuth.decision) | MISSING |
| POST | /oauth/mcp/token | environmentHttp.ts (mcpOAuth.token) | MISSING |
| POST | /oauth/mcp/revoke | environmentHttp.ts (mcpOAuth.revoke) | MISSING |
| GET | /api/orchestration/shell | environmentHttp.ts (orchestration.shellSnapshot) | served (rust-rewrite/server/src/auth/rpc.rs) |
| GET | /api/orchestration/threads/:threadId | environmentHttp.ts (orchestration.threadSnapshot) | MISSING |
| GET | /api/orchestration/threads/:threadId/transcript | environmentHttp.ts (orchestration.threadTranscript) | MISSING |
| GET | /api/orchestration/threads/:threadId/bounded | environmentHttp.ts (orchestration.threadBoundedSnapshot) | served (rust-rewrite/server/src/auth/rpc.rs) |
| GET | /api/orchestration/threads/:threadId/history | environmentHttp.ts (orchestration.threadHistoryPage) | served (rust-rewrite/server/src/auth/rpc.rs) |
| GET | /api/projects | environmentHttp.ts (projects.snapshot) | MISSING |
| POST | /api/projects/mutate | environmentHttp.ts (projects.mutate) | MISSING |
| POST | /api/pull-requests/diff | environmentHttp.ts (pullRequests.diff) | MISSING |
| GET | /api/voice/cloud/keys | environmentHttp.ts (voice.cloudKeys) | MISSING |
| POST | /api/voice/cloud/:provider/key | environmentHttp.ts (voice.setCloudKey) | MISSING |
| GET | /api/voice/cloud/openrouter/models | environmentHttp.ts (voice.cloudModels) | MISSING |
| POST | /api/voice/cloud/:provider/transcribe | environmentHttp.ts (voice.transcribeCloud) | MISSING |
| GET | /api/voice/status | environmentHttp.ts (voice.status) | MISSING |
| POST | /api/voice/models/prepare | environmentHttp.ts (voice.prepareModel) | MISSING |
| GET | /api/voice/models | environmentHttp.ts (voice.models) | MISSING |
| POST | /api/voice/models/download | environmentHttp.ts (voice.downloadModel) | MISSING |
| POST | /api/voice/models/select | environmentHttp.ts (voice.selectModel) | MISSING |
| POST | /api/voice/models/cancel | environmentHttp.ts (voice.cancelModelDownload) | MISSING |
| POST | /api/voice/models/remove | environmentHttp.ts (voice.removeModel) | MISSING |
| POST | /api/voice/models/link | environmentHttp.ts (voice.linkModels) | MISSING |
| POST | /api/voice/acceleration | environmentHttp.ts (voice.updateAcceleration) | MISSING |
| POST | /api/voice/model-unload-timeout | environmentHttp.ts (voice.updateModelUnloadTimeout) | MISSING |
| POST | /api/voice/transcribe | environmentHttp.ts (voice.transcribe) | MISSING |
| POST | /api/voice/post-process | environmentHttp.ts (voice.postProcess) | MISSING |
| POST | /api/connect/link-proof | environmentHttp.ts (connect.linkProof) | MISSING |
| POST | /api/connect/relay-config | environmentHttp.ts (connect.relayConfig) | MISSING |
| GET | /api/connect/link-state | environmentHttp.ts (connect.linkState) | MISSING |
| POST | /api/connect/reachability | environmentHttp.ts (connect.checkReachability) | MISSING |
| POST | /api/connect/unlink | environmentHttp.ts (connect.unlink) | MISSING |
| POST | /api/connect/preferences | environmentHttp.ts (connect.preferences) | MISSING |
| POST | /api/connect/live-activity-preference | environmentHttp.ts (connect.liveActivityPreference) | MISSING |
| POST | /api/t3-connect/health | environmentHttp.ts (connect.health) | MISSING |
| POST | /api/t3-connect/mint-credential | environmentHttp.ts (connect.t3MintCredential) | MISSING |
| POST | /api/peer-link/client-pairing | environmentHttp.ts (peerLink.clientPairing) | MISSING |
| POST | /api/hooks/:hookId/:token | environmentHttp.ts (webhooks.webhookPost) | MISSING |
| PUT | /api/hooks/:hookId/:token | environmentHttp.ts (webhooks.webhookPut) | MISSING |
| PATCH | /api/hooks/:hookId/:token | environmentHttp.ts (webhooks.webhookPatch) | MISSING |
| GET | /api/hooks/:hookId/:token | environmentHttp.ts (webhooks.webhookGet) | MISSING |
| GET | /callback | apps/server/src/cloud/CliTokenManager.ts | MISSING |
| ANY | /api/device-hub/* | apps/server/src/device/DeviceHubProxy.ts | MISSING |
| POST | /api/guest/redeem | apps/server/src/guest/http.ts | MISSING |
| POST | /api/guest/messages | apps/server/src/guest/http.ts | MISSING |
| GET | /api/guest/stream | apps/server/src/guest/http.ts | MISSING |
| GET | /api/guest/session | apps/server/src/guest/http.ts | MISSING |
| GET | /api/guest/render | apps/server/src/guest/http.ts | MISSING |
| GET | /api/guest/item | apps/server/src/guest/http.ts | MISSING |
| GET | /api/guest/history | apps/server/src/guest/http.ts | MISSING |
| GET | /api/guest/command-output | apps/server/src/guest/http.ts | MISSING |
| GET | /api/guest/attachment | apps/server/src/guest/http.ts | MISSING |
| GET | /api/guest/media | apps/server/src/guest/http.ts | MISSING |
| GET | /.well-known/t3/desktop-readiness | apps/server/src/http.ts | served (rust-rewrite/server/src/lib.rs) |
| POST | /api/observability/v1/traces | apps/server/src/http.ts | MISSING |
| GET | /api/assets/* | apps/server/src/http.ts | served (rust-rewrite/server/src/http_routes.rs) |
| POST | /api/attachments/upload/* | apps/server/src/http.ts | served (rust-rewrite/server/src/http_routes.rs) |
| GET | * | apps/server/src/http.ts | MISSING |
| POST | /mcp | apps/server/src/mcp/McpHttpServer.ts | MISSING |
| GET | /mcp | apps/server/src/mcp/McpHttpServer.ts | MISSING |
| GET | /api/links/thread/stream | apps/server/src/peer/linkThreadHttp.ts | MISSING |
| GET | /api/links/thread/history | apps/server/src/peer/linkThreadHttp.ts | MISSING |
| GET | /api/links/thread/item | apps/server/src/peer/linkThreadHttp.ts | MISSING |
| GET | /api/preview/tunnel | apps/server/src/preview/PreviewTunnel.ts | MISSING |
| GET | /api/preview-stream/* | apps/server/src/preview/ServerBrowserStream.ts | MISSING |
| POST | /api/preview-stream/upload | apps/server/src/preview/ServerBrowserStream.ts | MISSING |
| GET | /ws/voice | apps/server/src/speech/stream.ts | MISSING |
| GET | /ws | apps/server/src/ws.ts | served (rust-rewrite/server/src/auth/rpc.rs) |

```
original routes: 86   rust routes registered: 38   gap: 73
```
