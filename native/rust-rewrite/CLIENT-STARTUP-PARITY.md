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
| Discovery | Rust descriptor and identity endpoint tested. | Descriptor currently omits `orchestrationProtocolVersion`. Pinned clients treat it as 1 and reject normal 2 startup. |
| Web cookie auth | One-use local bootstrap, session probe, strict loopback Host/Origin, and HttpOnly cookie tested. | The unchanged web primary browser upgrades with the cookie; Rust currently requires an explicitly minted one-use RPC ticket. Auth payloads still need to be decoded by the stock HTTP client in the harness. |
| Native mobile auth | Cookie-backed ticket path and one-use behavior tested. | No original `/oauth/token` direct pairing exchange, bearer auth at the ticket endpoint, or DPoP lifecycle. Existing tests mint a ticket using a fixture cookie, not a saved mobile credential. |
| Initial config and shell | `tools/smoke_rpc.py`, `tools/smoke_keybinding_config.py`, and the shell fixture smokes exercise original codecs, an initial config stream, and fixture snapshot/cursor reconnect. | These are selective contract tests with a purpose-built harness, not the original session factory, desktop lifecycle welcome, or full web/mobile shell. |

## Smallest next acceptance target

Exercise the **unchanged local web startup transport** against a Rust
loopback fixture, before adding a remote or mobile credential flow. Add
explicit fixture-only negotiation and a cookie upgrade with existing
Host/Origin, expiration, and read-only constraints. Keep the default
descriptor unchanged and the current bound-ticket tests passing. Use the
pinned resolver/session factory and original HTTP codecs against the loopback
server, not a patched client that manufactures a ticket or bypasses preflight.

Proposed repeatable test (not run by this audit): build the Rust server via
`bash tools/check_port.sh --offline --server-only`, start it with a fresh
temporary fixture directory and per-run synthetic bootstrap, and drive the
pinned browser runtime with a fresh browser context on the same origin.
Assert signed-out → bootstrap → authenticated state; discovery ID and
protocol; credentialed upgrade without a ticket; original config snapshot
providing session readiness; original shell projection of the fixture thread;
and reconnect without duplicate rows. Keep a negative case for an
incompatible descriptor, an unauthenticated upgrade, and a foreign Origin.
When testing the actual web UI, serve its unmodified pinned build on that
same authorized fixture origin and check welcome/lifecycle separately
rather than masking missing RPCs in the harness. No live credentials,
network exposure, or graphical parity claim is part of this gate.
