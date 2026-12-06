# Original web and mobile startup: source audit

Reference: `manpreets-code` at `02d727552763da9f5440b9c96271f8152dae2454`.
This is a source audit for RUST-COMPAT-01, not a claim that an original app
has connected. Scope: the ordinary local web shell and a newly paired native
mobile direct environment. Guest, hosted-static, relay, SSH, and upgrade
flows are not covered by this audit.

## Web: ordinary local browser session

1. The root route resolves the primary auth gate before showing authenticated
   surfaces. It first calls `GET /api/auth/session`. If a credential is
   supplied and bootstrap is needed, it posts `{credential}` to
   `/api/auth/browser-session` and then polls the session endpoint until
   authenticated. An existing session normally skips exchange; deliberate
   replacement on `/pair` has its own branch. Source:
   `apps/web/src/routes/__root.tsx` (`Route.beforeLoad`) and
   `apps/web/src/environments/primary/auth.ts`
   (`resolveInitialServerAuthGateState`, `bootstrapServerAuth`).
2. The shared resolver verifies the environment descriptor and identity and
   requires orchestration protocol **2**. An absent version is treated as 1.
   The browser-cookie primary broker builds the `/ws` URL **without a
   ticket**; it relies on the already established same-origin cookie. The
   resolver appends the protocol and client capability query parameters.
   Source: `packages/client-runtime/src/connection/{resolver,compatibility}.ts`
   and `packages/contracts/src/environment.ts`.
3. The Effect RPC session opens the socket and starts
   `subscribeServerConfig`. A `snapshot` with matching
   `config.environment.environmentId` is the session-ready gate.
   `server.probe` waits for initial config when requested; it is not a
   universal first RPC. Shell state can start an HTTP
   `GET /api/orchestration/shell` preload for eligible routes and consumes
   `orchestration.subscribeShell` snapshots or cursor replay; do not insist
   on a total ordering between this work and config. The authenticated web
   UI also subscribes to `subscribeServerLifecycle` for welcome/state data;
   that is separate from socket readiness. Sources:
   `packages/client-runtime/src/rpc/session.ts` (`serverConfigSource`,
   `initialConfig`, `ready`, `probe`),
   `packages/client-runtime/src/state/{shell,shellSnapshotHttp,server}.ts`,
   and `apps/web/src/state/server.ts`.

## Mobile: direct pairing and connection

1. The direct pairing flow resolves the input target, fetches the public
   descriptor at `/.well-known/t3/environment`, checks expected identity
   and compatibility **before** redeeming a one-use code, and checks the
   registry for a known address when applicable. Supported self-upgrade is
   an exception, not a normal successful connection. Pairing posts an
   OAuth token exchange to `/oauth/token`, normally obtaining a bearer
   access token; it chooses DPoP when renewal is advertised and a signer
   produces a proof. The token is recorded by the credential store. Sources:
   `apps/mobile/src/connection/onboarding.ts`,
   `packages/client-runtime/src/connection/onboarding.ts`
   (`preparePairingRegistration`), and
   `packages/client-runtime/src/authorization/remote.ts`.
2. Saved direct bearer startup verifies the endpoint's descriptor/identity,
   then the default client requests an RPC-scoped ticket via
   `POST /api/auth/websocket-ticket/rpc` with bearer auth and opens
   `/ws` with the ticket and orchestration protocol. The shared
   authorization service also supports a direct-header option, but the
   pinned mobile `layerWithOptions` does not enable it. DPoP can require a
   signed ticket request and a proof bound to the upgrade URL; it is not
   interchangeable with a browser cookie or bearer. Sources:
   `apps/mobile/src/connection/runtime.ts`,
   `packages/client-runtime/src/authorization/{service,remote}.ts`, and
   `packages/client-runtime/src/connection/{resolver,driver}.ts`.
3. Mobile uses the same config-snapshot gate, with mobile-specific options
   (notably omitted keybindings and on-demand provider catalogs). Shell
   preload/subscription and thread loads are separate consumers of the
   session, not additional authentication steps. Foreground recovery,
   relay/DPoP renewal, and actual mobile UI need separate tests.

## Rust evidence versus blockers

| Surface | Evidence on the Rust branch | Gap before unchanged client startup |
| --- | --- | --- |
| Discovery | Rust descriptor and identity endpoint tested. | Default still omits `orchestrationProtocolVersion`; explicit `--test-web-startup` fixture advertises 2. The original resolver accepts the fixture descriptor in the Node smoke. |
| Web cookie auth | One-use local bootstrap, session probe, strict loopback Host/Origin, and HttpOnly cookie tested. | The explicit read-only web fixture admits exact-origin cookie upgrades without a ticket. The harness decodes live auth payloads with pinned HTTP schemas; The stock browser shell and its sign-in UI are still unverified. |
| Native mobile auth | Cookie-backed ticket path and one-use behavior tested. | No original `/oauth/token` direct pairing exchange, bearer auth at the ticket endpoint, or DPoP lifecycle. Existing tests mint a ticket using a fixture cookie, not a saved mobile credential. |
| Initial config and shell | `tools/smoke_rpc.py`, `tools/smoke_keybinding_config.py`, and the shell fixture smokes exercise original codecs, an initial config stream, and fixture snapshot/cursor reconnect. | The unchanged original session factory reaches ready, config, probe, shell and lifecycle welcome on two successive Node connections. No web/mobile UI was launched. |

## Original client runtime smoke

With the pinned TypeScript workspace dependencies installed (in particular
Effect and `gt-i18n` in the original runtime, contracts and shared packages)
and a built server, run:

```sh
node tools/smoke_original_runtime.mjs /absolute/path/to/t3-native-server
```

The smoke launches the isolated, read-only fixture with a fresh bootstrap
nonce and uses the unmodified descriptor fetcher, connection resolver and RPC
session factory. The adapter supplies the fixture cookie and Origin to Node’s
WebSocket implementation as a browser would; it never injects a ticket or
calls remote auth. The original runtime reaches ready, initial config, probe,
shell snapshot and lifecycle welcome on a real local socket, then repeats
the exchange on a fresh connection. It also loads the exact seeded messages
through the original bounded HTTP helper and typed RPC client, then resumes
the thread from a partial cursor without duplicating its user message.
The contract smoke separately verifies
signed-out/sign-in responses, negative Origin, mutations and ticket paths,
and shell snapshot/reconnect contents. The lifecycle fixture sends one welcome
per subscription but does not synthesize the subsequent server-ready event.

## Next: unchanged browser shell

Build the unchanged pinned web app and serve only its static output through a
browser test at the live Rust fixture origin. Let discovery, auth, shell HTTP
and WebSocket reach Rust directly; a differently hosted Vite proxy cannot
satisfy strict Host/Origin. Verify that the original app signs in and shows the
seeded project/thread and welcome; loading a bundle alone is not acceptance.
No live provider, remote auth, native visual or mobile claim follows.

### Pinned build recipe

In a clean checkout of original commit
`02d727552763da9f5440b9c96271f8152dae2454` with Node 26.13.1 and pnpm 12.14.0:

```sh
pnpm --filter '@t3tools/web...' install --ignore-scripts --frozen-lockfile
T3CODE_SINGLE_ORIGIN_DEV=1 T3CODE_BUILT_DEV=1 T3CODE_WEB_SOURCEMAP=0 \
  pnpm --filter @t3tools/web run build
```

The documented dev build watches; stop it after the first successful build.
Install the web workspace's pinned Playwright Chromium on a compatible host,
then use this branch's candidate smoke harness with an explicit original
`apps/web/dist`:

```sh
node tools/smoke_original_browser.mjs /path/to/t3-native-server /path/to/original/apps/web/dist
```

The bundle built successfully; the harness is syntax-checked but this
validation host could not download Chromium (HTTP 403), so actual UI boot
and rendering are still unverified. Preserve the clean original commit and
asset manifest with any future browser evidence. The harness supplies static
assets only and does not substitute a session, a WebSocket ticket, backend
responses, or authentication.

## Original thread title edit on actual native metadata

With `--enable-project-rpc-title-compat` on the dedicated native project
server (launcher alias `--rpc-title-compat`), an authenticated same-origin
single-use socket ticket enables **only** the `thread.metadata.update`
title form of `orchestration.dispatchCommand`. It edits actual catalog
records and shares exact receipts with the native endpoint. The server
continues to advertise no full original orchestration support in this
mode, and the unchanged full web/mobile clients do not yet use this slice.

### Private project-only shell read

With the separate `--enable-project-rpc-shell-compat` (launcher
`--rpc-shell-compat`), `GET /api/orchestration/shell` without a query can
return the original project-shell JSON shape for a catalog with actual
linked projects and no threads. It requires the native session cookie,
an explicit exact Origin and protocol header 2. The operator opt-in
allows the authenticated recipient to see the saved absolute workspace
paths; the default still never exposes them. Incomplete or unsupported
catalogs fail closed. This is not a browser bootstrap, a thread stream,
or full original client compatibility.

The real project-only snapshot and title-edit loopback checks also passed
their focused pinned Effect codec checks with the original dependencies
available. Those checks verify the supported shapes, and do not load the
unchanged browser or mobile application.

The separate `--enable-project-rpc-archive-compat` listener option
(launcher `--rpc-archive-compat`) accepts the original two-field
thread archive and restore commands through the same strict raw frame
decoder and one-use ticket boundary, without needing title compatibility.
This option refuses synthetic chat at startup; it does not control an
active provider or another concurrent server using the same state directory.

The independently gated `--enable-project-rpc-pin-compat` listener option
(launcher `--rpc-pin-compat`) accepts `thread.pin` and `thread.unpin` in a
non-chat native catalog. Original RPC writes and private native HTTP writes
share durable receipts, including retries after restart. The narrow decoder
requires native UUIDs, bounds the order key, and rejects explicit null and
unknown fields even where the original codec would normalize or discard them.
There is no reorder command, original thread read, synthetic pin event, or
shell cursor upgrade. A receipt sequence is not an original event cursor.
