# RUST-SWARM-PREVIEW: preview RPC family

- **ID:** RUST-SWARM-PREVIEW
- **Owner:** swarm worker (preview family)
- **State:** ready for review
- **Branch:** `swarm2/preview`
- **Base SHA:** `583dc417`
- **Methods:** 12 of 12 done

## Changed files

- `server/Cargo.toml`: `url = "2"` (one new crate; `Cargo.lock` gains it and
  its `idna`/`icu_*` tree). `normalizePreviewUrl` is WHATWG URL parsing —
  punycode, default-port dropping, path collapsing, percent-encoding — and a
  hand-rolled parser would have been the wrong kind of guess.
- `server/src/services/mod.rs`: the `pub mod preview;` line and one dispatch
  line, as COMMON.md allows.
- `server/src/services/preview.rs`: the method/scope table, the per-state-dir
  registry, payload decode before the scope check, `dispatch` and
  `dispatch_for_viewer`.
- `server/src/services/preview/url.rs`: `normalizePreviewUrl`
  (`apps/server/src/preview/url.ts`) and `PreviewInvalidUrlError`.
- `server/src/services/preview/decode.rs`: schema-shaped decode helpers
  (`Schema.Trim`, UTF-16 length bounds, exact number literals).
- `server/src/services/preview/input.rs`: strict decoders for all 12 payloads
  with the contract's own constants, presets, zoom levels and color pattern.
- `server/src/services/preview/sessions.rs`: the session registry and event
  stream (`apps/server/src/preview/Manager.ts`).
- `server/src/services/preview/profiles.rs`: the reported browser-profile
  catalog, its persisted file and `clearProfile`.
- `server/src/services/preview/theme.rs`: the per-thread HTML preview palette
  registry the renderer reads (`apps/server/src/htmlRender/`).
- `server/src/services/preview/listeners.rs`: `/proc/net/tcp*` and `lsof`
  parsing, owner attribution, the projection into `DiscoveredLocalServer`.
- `server/src/services/preview/probe.rs`: the configured-URL HTTP probe.
- `server/src/services/preview/discovery.rs`: the 3 s poll, caches,
  subscriber diffing and `stopLocalServer`
  (`apps/server/src/preview/PortScanner.ts`).
- `server/tests/services_preview.rs`, `server/fixtures/preview-wire.json`,
  `tools/verify-preview.mjs`.

## Methods

| Method | Scope | Result |
| --- | --- | --- |
| `preview.open` | `preview:operate` | `PreviewSessionSnapshot`; new tab or re-navigate, `opened`/`navigated` event |
| `preview.resize` | `preview:operate` | snapshot; `resized` event, `PreviewSessionLookupError` if absent |
| `preview.adjust` | `preview:operate` | snapshot; colour scheme, zoom, `hardReload`, `clear` ride on `resized` |
| `preview.close` | `preview:operate` | void; one tab or a thread's tabs, `closed` event |
| `preview.list` | `orchestration:read` | `PreviewListResult`, sessions by `updatedAt`, with `serverEpoch` and `revision` |
| `preview.clearProfile` | `preview:operate` | void; removes the profile partition, `PreviewClearProfileError` on failure |
| `preview.reportProfiles` | `preview:operate` | void; the client's profile catalog and recording frame rate |
| `preview.reportStatus` | `preview:operate` | void; `navStatus`, nav buttons, `navigated`/`failed`, `PreviewControlRequiredError` for a server tab |
| `preview.stopLocalServer` | `terminal:operate` | void; SIGTERM then SIGKILL to the server's own group |
| `subscribePreviewEvents` | `orchestration:read` | stream of `PreviewEvent`, no initial chunk |
| `subscribeHtmlPreviewTheme` | `orchestration:read` | stream: `true` once; the registration lives as long as the stream |
| `subscribeDiscoveredLocalServers` | `orchestration:read` | stream of `DiscoveredLocalServerList`, a scan now then on change |

## Behavior

- One `PreviewServices` per `state_dir` in a process-wide registry, so the
  server browser host, an agent and the RPC lane see the same sessions.
- Sessions keep insertion order (a JS `Map`); `revision` is monotonic and
  bumps only when an event publishes, inside the state lock, so a listener's
  `revision` always matches the `preview.list` it could have read.
  `serverEpoch` is a v4 uuid per process; tab ids are a module-global base-36
  counter (`tab_<n>`), and a server-runtime tab appends `_<serverEpoch>`.
- `normalizePreviewUrl` parity is pinned by a 25-case table test whose
  expected values were produced by running the original TypeScript function:
  `localhost:443` stays HTTP on port 443, `http://localhost:80` drops the
  port, `//example.com/x` collapses, an IDN host punycodes, `a b` percent-
  encodes, and `inputLength` counts UTF-16 units.
- Profiles: built-ins first (`default`, `incognito`), then the reported ones
  deduped by id, a reported `incognito` becoming persistent, the newest
  report's default winning. Written atomically to
  `server-browser/reported-profiles.json` only when the union changes; an
  invalid file is ignored, as the original ignores a failed decode.
  `clearProfile` removes `server-browser/profiles/<encodeURIComponent(id)>`,
  treats a missing directory as success and is a no-op for `incognito`.
- Discovery: `/proc/net/tcp` and `/proc/net/tcp6` give loopback listeners
  (little-endian hex local addresses); owners come from walking `/proc/<pid>/fd`
  for the socket inode under a 50,000-fd budget with three miss attempts, and
  `lsof -F pcn` is the fallback. A listener is attributed to a terminal from
  the registered process groups, or to an agent from `T3CODE_THREAD_ID` in
  `/proc/<pid>/environ`, skipping DevTools browsers
  (`--remote-debugging-port=`) and the server's own agent CLIs. Configured
  URLs are probed over HTTP with a 15 s cache keyed by (cache key, pid). The
  poll is 3 s while a subscriber is retained, and each subscriber only gets a
  chunk when its own projection changes.
- `stopLocalServer` refuses with `not-found` when the port is not in the
  retained snapshot, `shared-group` when the group holds the server, an agent
  or a terminal shell, `unsupported` off Linux, and `signal-failed` when the
  kill fails; otherwise SIGTERM, a 3 s grace, then SIGKILL to the group.
- Stream lifetimes are exact without a disconnect hook: the theme
  registration and the discovery subscription are released by a `Drop` guard
  held inside a task that awaits `sender.closed()`, which fires on a dropped
  receiver and on an aborted task.
- A malformed payload returns `{"_tag":"PreviewInvalidPayload","method",
  "message"}`, which the RPC lane turns into a defect, matching the
  original's schema rejection before any handler runs. Void success is
  `Value::Null`; the original's `Void` success schema decodes `null` and
  refuses `true` and `undefined`.

## Commands and results

From `native/rust-rewrite`, with `CARGO_PROFILE_DEV_DEBUG=0
CARGO_INCREMENTAL=0`:

- `cargo fmt --all --check`: clean.
- `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings`:
  clean.
- `cargo test --locked -p t3-native-server`: 415 passed, 1 ignored in the lib
  (59 of them `services::preview::*`), 27 in `tests/services_preview.rs`, and
  every other family's suite unchanged. The preview integration file passed
  three runs in a row and leaves no child behind.
- Tests open real `127.0.0.1:0` listeners for the probe and discovery paths
  and re-exec the test binary in its own process group for a real stop. No
  test reaches the network.

Schema decode, from `packages/contracts`:

- `T3_UPDATE_FIXTURES=1 cargo test --locked -p t3-native-server --test
  services_preview the_pinned_wire_fixture` writes
  `server/fixtures/preview-wire.json` from live dispatch output, with the tab
  counter, timestamps, epoch, ports and pids pinned. Without the variable the
  test compares, so the fixture cannot drift from the code.
- `node --experimental-strip-types --no-warnings
  ../../native/rust-rewrite/tools/verify-preview.mjs`: `Original TypeScript
  schemas accepted 44 pinned preview payloads and replies across 12 methods.`
  Every method's payload, success and error sample goes through
  `Schema.toCodecJson` with `onExcessProperty: "error"`, from
  `WsRpcGroup.requests.get(tag)`. A streaming Rpc's `successSchema` is an
  opaque `Declaration` with no type parameters, so the three streams' items
  are decoded with `PreviewEvent`, `Schema.Literal(true)` and
  `DiscoveredLocalServerList` imported from `packages/contracts/src/preview.ts`
  — the same way `tools/verify-shell-stream-schema.mjs` and
  `tools/verify-git-local-status.mjs` reach a stream's item schema.
- That check found and fixed a real difference: `Schema.TaggedError`'s
  `message` is a getter, not a field, so the three `PreviewError` members must
  not carry one, while `EnvironmentAuthorizationError` requires it.

## Integrator notes

- Route the 12 tags to `services::preview::dispatch`, which is already wired
  in `services::route`. For per-connection profile reports, call
  `services::preview::dispatch_for_viewer(ctx, connection_id, tag, payload)`
  and `PreviewServices::forget_viewer` when the connection closes; plain
  `dispatch` uses one shared viewer.
- The server browser host drives a server-runtime tab through
  `PreviewServices::sessions()`: `report_status(input, server_controlled)`,
  `mark_headless`, `announce`, `request_reveal` and `close`.
- The terminal family should call
  `discovery().register_terminal_processes(thread_id, terminal_id, pids)` and
  `unregister_terminal`, and an agent runner `discovery().track_agent()`, so
  a listener is attributed rather than left unowned.
- `recording_frame_rate()` and `profile_catalog()` are what an agent
  recording and a profile launch read.

## Remaining gaps

- The probe never confirms an https dev server (no TLS client here); such a
  listener still appears through the `/proc` projection, without the
  configured-URL confirmation.
- Listener discovery is Linux-only: the original's Windows `netstat` path and
  macOS specifics are not ported, and `stopLocalServer` answers `unsupported`
  elsewhere. `lsof` is used where it exists.
- `launcher_pid` is always `None`, so a listener owned by a desktop launcher
  is not excluded; the original learns that pid from its own launcher.
- Per-connection profile reports collapse to one viewer until the lane passes
  a connection id to `dispatch_for_viewer`.
- The original's `BackgroundPolicy` foreground gating (pausing the poll when
  no window is focused) is not ported; the poll follows subscriber retention
  instead.
- No agent command-stop watchers: the original also stops a server when the
  agent command that started it ends.
- Anything that needs a client is state and events only: `registerBeforeClose`
  handlers, `reveal` as a request on the snapshot, and closing a live Chromium
  context on `clearProfile` (the partition is removed; a running context is
  not torn down).
