# Provider parity gate

Reference: `manpreets-code` at `02d727552763da9f5440b9c96271f8152dae2454`.
Match the product behavior, UI, and protocol of that revision. The desktop,
backend, and integrations owned by the app are Rust. Existing provider
runtimes and binaries remain independently implemented protocol peers;
they are not an Electron or TypeScript fallback for the app.

## Built-in and ACP sources

The baseline list is `apps/server/src/provider/builtInDrivers.ts`.
Preserve each registered driver and its instances: **Codex, Claude, Cursor,
Fx, OpenCode, Antigravity, Kiro, Pi, Muse, and ACP Registry**. Use each
driver's own capability mapping and tests. Do not substitute a generic chat
endpoint for a native provider protocol, or assume the same runtime protocol
for every driver. For example, Fx and Kiro explicitly use the shared ACP
adapter; the Codex App Server is a separate JSON-RPC transport.

ACP Registry and local ACP commands share the original registry provider
settings shape (`packages/provider-acp-registry/src/settings.ts`). Keep both
entry paths. Registry distribution options include binary, npx and uvx; the
settings also support automatic selection. Coverage must include the flavor
implementations under `packages/provider-acp-registry/src/server/` (for
example Claude, Copilot, Devin, Droid, Kimi, OMP and OpenCode) and a compatible
custom/local ACP agent. Check supported operations per flavor; registry
contents are not a fixed list of built-ins.

## What must match

| Surface | Pinned source | Required evidence |
| --- | --- | --- |
| Instance and model selection | `apps/server/src/provider/ProviderInstanceRegistry*.ts`, `packages/provider-*/src/settings.ts`, renderer provider forms | Same instance isolation, enabled state, discovery, ordering, default and custom models, and missing or disabled selections. Verify saved settings across restart and preserve distinct instances. |
| ACP setup and management | `packages/contracts/src/acpRegistry.ts`, `packages/provider-acp-registry/src/server/{AcpRegistrySupport,probe,auth,authenticationState}.ts` | Same search/prepare/probe, distribution/install integrity and opt-in, configuration, auth-method selection, URL auth handoff, failure/cancel/retry, logout and uninstall where supported. Compare setup forms and success/error states. |
| Session and provider settings | `packages/effect-acp/src/schema.ts`, `packages/provider-acp/src/server/{AcpSessionRuntime,sessionConfig,runtimeModel}.ts`, `apps/server/src/provider/AcpRegistrySessions.ts` | Negotiate version/capabilities; create, list, load, import, resume and delete when offered. Preserve model, mode and changing config options plus restart/reconnection behavior. Unavailable capabilities must not be advertised. |
| Runs and permissions | `packages/provider-acp/src/server/{adapter,clientPolicy,clientTerminals,elicitationForm,mcpOverAcpBridge}.ts`, per-driver adapter, original replay fixtures | Verify text/plan/tool updates, requests for permission and input, allowed/denied decisions, cancellation, final status, provider errors, and disconnects. Preserve scope and approvals; do not execute an unapproved action to satisfy a callback. Test only disposable, authorized scenarios. |
| Provider-specific behavior | Built-in/registry driver tests and `apps/server/src/orchestration-v2/testkit/` replay suites | For each provider, record capabilities, auth flows, usage and limits, model options and session UX actually offered in the pinned fork. Compare original and Rust request/event sequences; run a real disposable integration before marking that provider verified. |

Track wire compatibility, behavior, and UI evidence separately. Code that
recognizes settings is not an operational provider. Mocks and replay fixtures
can prove parser and event behavior but do not prove installation, account
setup, a real streamed turn, or resumed sessions. No provider on the Rust
branch has real integration parity verified. Leave production state and user
credentials untouched. No installs, authentication, or tool actions during
an unattended verification run without separate authorization.

See [the visual and feature gates](PARITY.md) and the
[workstream map](WORKSTREAMS.md) for cross-cutting acceptance.

### Permission smoke boundary

The native project preview supports explicit **Allow once** and **Deny**
for one generated ACP v2 callback, modeled on the pinned provider
adapter's `session/request_permission` outcome shape. The fixed label
and the two fixed options cannot authorize any real tool or file access.
The authenticated loopback tests check missing auth, Host/Origin,
wrong run/challenge, replay, Stop, expiry, and restart. The default
transport still rejects unsolicited calls, including permission and
filesystem requests. Real provider permissions and matched graphical
states remain separate acceptance items.

### Native custom local draft boundary

The app-owned project browser provides a separate, opt-in **Providers**
screen for disabled local drafts. It validates and saves literal configuration
in the dedicated preview state. Rename and confirmed removal require the
current revision. This is not the pinned active-provider mutation: there
is no registry installation, credential flow, activation, or live runtime.
Never put tokens, passwords, or personal data in commands or arguments.

### Restored text and disposable launch requirements

The injected Rust ACP adapter can now bind its session cwd to an explicit
private directory and own a caller-started child through its stdio pipes.
The bound transport has separate startup and prompt deadlines without
changing the short fixture deadlines. Closing the I/O owner can stop and
reap the direct child; it does not contain descendants, network access, or
filesystem access. The binding neither launches a configured provider nor
sets its model. The normal composer still needs an explicitly admitted
provider instance, a real handshake-to-thread binding, and a sandboxed
supervisor before enabling that path.

The Rust text session can resume a previously named ACP session over
already-owned streams. V1 load and V2 resume are generation-specific.
Replay is bounded and is not emitted as new assistant output. V2
duplicates can be rejected using known message IDs; V1 has no such IDs
and relies on the ordered replay barrier. Tests use generated peers.

The bound-session engine can stage the returned ACP session identity,
dispatch one claimed prompt, and settle an exact completion or confirmed
Stop in SQLite. Its owning reader keeps provisional text out of saved
history. The current synthetic acceptance tests use a disposable project
and fresh provider scope. This is not a normal app launch, a provider
session restore, or evidence that a production provider has been run.

The ACP option writer also handles an advertised empty select choice in
both protocol generations, without mixing it up with the literal
`_t3/empty` display choice from the pinned reference. This is a tested
wire-data increment, not a live provider picker or settings flow.
The text session can also use an explicit write to an advertised option
over an existing stream, retaining bounded setup metadata from startup,
restore, and completed writes. Generated V1/V2 peers exercise the exchange;
no provider runtime, idle subscription, or production setup is enabled.

The inert launch contract is not a provider runner or a host attestation.
It can describe required immutable artifacts, project/workdir binding,
resource limits, isolation and whole-tree cleanup, but this build has
no independently qualifying backend and returns unsupported. Do not
treat process environment clearing, an available sandbox binary or
confirmed ACP cancellation as containment.
