# RUST-SWARM-DEVICE: device RPC family

- **ID:** RUST-SWARM-DEVICE
- **Owner:** swarm worker (device family)
- **State:** ready for review
- **Branch:** `swarm3/device`
- **Base SHA:** `86a945cb`
- **Methods:** 11 of 11 done
- **New crates:** none. Cargo.toml and Cargo.lock are untouched.

## Changed files

- `server/src/services/mod.rs`: the `pub mod device;` line and one dispatch
  line, as COMMON3.md allows.
- `server/src/services/device.rs`: the method/scope table, payload decode
  before the scope check, the two scope escalations, and the seam the two
  non-RPC callers use (`DeviceServices`, `device_services`).
- `server/src/services/device/state.rs`: `DeviceService` itself — the
  published state and its wire split, the host registry, readiness, listing,
  sessions, open/close/shutdown, detail/action, screenshot and the two
  credential checks.
- `server/src/services/device/decode.rs`: strict decoders for all 11 payloads,
  with the contract's own literals, bounds and secret-value union.
- `server/src/services/device/errors.rs`: the family's tagged errors and the
  `message` each one's getter builds.
- `server/src/services/device/settings.rs`: the three flags, the three
  configured host lists and each saved host's credential, read and written in
  `settings.json` without disturbing another family's keys.
- `server/src/services/device/local.rs`: the local host — Android SDK
  detection, platform availability, the hub child with its token, the restart
  backoff, the agent daemon, serve-sim helper paths.
- `server/src/services/device/hub.rs`: the device-hub HTTP API, its adb and
  `emulator -list-avds` fallbacks, boot/attach/shutdown, screenshots and
  `extractPng`.
- `server/src/services/device/toolchain.rs`: the pinned npm tool trees, their
  `.install-complete` sentinel, the install and the reported versions.
- `server/src/services/device/actions.rs`: `runDeviceAction` and
  `readDeviceDetail` for both platforms.
- `server/src/services/device/ssh.rs`: the bootstrap script, probe, start,
  stop and the `ssh -L` forward.
- `server/src/services/device/eas.rs`: the Expo Simulators GraphQL client,
  the session ledger and the orphan reaper.
- `server/src/services/device/simlock.rs`: the Simlock gateway client, leases
  and the agent-device CLI.
- `server/src/services/device/run.rs`: the local/SSH command runner.
- `server/src/services/device/http.rs`: plain-TCP HTTP for `http://` and
  `curl` for `https://`, because the crate has no HTTP client.
- `server/src/services/device/device-tool-versions.json`,
  `ssh-bootstrap.js`, `ssh-environment.sh`: the originals' own pinned data.
- `server/tests/services_device.rs`, `server/fixtures/device-wire.json`,
  `tools/verify-device.mjs`.

## Methods

| Method | Scope | Result |
| --- | --- | --- |
| `device.configure` | `settings:write` | state; writes the three flags, stops hosts when support or agent access goes off, then lists |
| `device.testHost` | `settings:write` | `DeviceHostSummary` from one SSH probe |
| `device.easAccount` | `settings:write` (+`providers:manage` for a secret reference) | `DeviceEasAccount` from Expo's `viewer` |
| `device.simlockIdentity` | `settings:write` (+`providers:manage` for a secret reference) | `DeviceSimlockIdentity` from `GET /v1/identity`, refused unless the role is `agent` |
| `device.list` | `orchestration:read` (+`orchestration:operate` for `updateTool` or `retryHostId`) | state; `inspectOnly` reports installed tools without starting anything |
| `device.open` | `orchestration:operate` | `DeviceSession`; boots when asked, publishes the booting device meanwhile |
| `device.close` | `orchestration:operate` | void; with `shutdown`, every thread's session on that device ends |
| `device.shutdown` | `orchestration:operate` | void; sessions retire before the power-off |
| `device.detail` | `orchestration:read` | `DeviceDetail`: the settings and foreground app the device reports |
| `device.action` | `orchestration:operate` | `DeviceDetail` read back after the action |
| `subscribeDeviceState` | `orchestration:read` | stream of `DeviceServiceState`, the current state first |

## Behavior

- One `Service` per `state_dir` in a process-wide registry, so the RPC lane,
  the device-hub HTTP route and the agent's device tools see the same hosts,
  devices and sessions. `revision` bumps inside the state lock on every
  publish, and `stateStream` subscribes before it reads, so no change is lost
  between the initial state and the first update.
- `DeviceServiceState` is split on the way out as the contract's encode does:
  `hosts` carries only `local | ssh`, Expo hosts travel as `easHosts` and
  Simlock hosts as `simlockHosts`, so a client from before either kind still
  decodes the state.
- `device.list`'s four-way branch follows `ws.ts`: `inspectOnly && !updateTool`
  inspects; otherwise the operate scope is checked and `updateTool`,
  `retryHostId` or a plain listing runs. `requiredScopeForDeviceList` raises
  the read scope the same way.
- Four host kinds. **local**: the pinned `expo-device-hub` npm package run as
  a `node` child on a reserved loopback port with `--require-token`, its
  session token read from its own startup line and never published. **ssh**: the
  bootstrap script on the remote's stdin in probe/start/stop modes, with
  `ssh -L` forwarding the remote hub and daemon ports to loopback; the server
  holds the only write end of that child's stdin, so the remote `cat` sees EOF
  and ssh exits with this server. **eas**: Expo's Simulators GraphQL API, with
  a session ledger on disk and a reaper that stops a session a crash left
  behind, because Expo still bills it. **simlock**: the gateway's HTTP API plus
  the pinned `agent-device` CLI, with each listing renewing the leases this
  server still holds.
- `base_ssh_args` sets `BatchMode`, `ConnectTimeout`, `RemoteCommand=none` and
  `RequestTTY=no` and deliberately sets no `StrictHostKeyChecking`, so an
  unknown or changed host key fails closed against the user's own config
  rather than being accepted for them. A test asserts the probe sets none.
- A session's key is `${hostId}\0${deviceId}\0${threadId}\0${openedAt}`. A
  host that ends devices itself (Expo at its limits, an expired Simlock lease)
  drops sessions on a device it no longer lists; a local or SSH host can miss
  a device for one listing, so its sessions stay.
- Secrets never reach the state. A literal credential lives in
  `state_dir/secrets/<slot>.bin` and reads back as `SECRET_REDACTED`; a
  `SecretReference` this port cannot resolve is reported as unresolved rather
  than silently replaced by the environment's token.
- Expo's own text never reaches the browser: `expo_reason` maps an
  `ExpoApiError` to one of three categories, so a 401 says Expo rejected the
  credential without quoting Expo's body. The Simlock gateway's body is
  treated the same way.
- A malformed payload returns `{"_tag":"DeviceInvalidPayload","message"}`,
  which the RPC lane turns into a defect, matching the original's schema
  rejection before any handler runs. Void success is `Value::Null`.
- Deep await chains are boxed. A debug build gives each tokio worker 2 MiB,
  and `device.open` on a failing boot measured 1.53 MiB before the dispatch
  arms, the action tables, `ensure_hub_ready` and `resolve_device` were boxed;
  it now peaks at 0.77 MiB. Without that a `#[tokio::main]` worker aborts the
  whole server on a stack overflow, which is why the arms are boxed rather
  than the test given a bigger stack.

## Commands and results

From `native/rust-rewrite`, with `CARGO_PROFILE_DEV_DEBUG=0
CARGO_INCREMENTAL=0`:

- `cargo fmt --all --check`: clean.
- `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings`:
  clean, with no `allow` added anywhere in the family.
- `cargo test --locked -p t3-native-server`: 1057 passed, 0 failed. 143 of the
  lib's tests are `services::device::*`, and `tests/services_device.rs` holds
  25. Every other family's suite is unchanged.
- No test reaches the network. The tools the original drives are stub
  executables on a process-wide PATH (`adb`, `emulator`, `ffmpeg`, `ssh`,
  under a stub Android SDK root), the device hub is a small Node program
  installed where the pin goes so `toolchain::ensure` is a no-op and no npm
  runs, and the Simlock gateway is a loopback HTTP server inside the test.
  `EXPO_TOKEN` and the agent-device daemon variables are cleared, so a real
  credential in the environment is never spent.

Schema decode, from `packages/contracts`:

- `T3_UPDATE_FIXTURES=1 cargo test --locked -p t3-native-server --test
  services_device the_pinned_wire` writes `server/fixtures/device-wire.json`
  from live dispatch output, with the two timestamps, the gateway port and the
  state directory pinned, and with a republished state skipped unless it
  differs in something other than its revision. Without the variable the test
  compares, so the fixture cannot drift from the code.
- `node --experimental-strip-types --no-warnings
  ../../native/rust-rewrite/tools/verify-device.mjs`: `Original TypeScript
  schemas accepted 39 pinned device payloads and replies across 11 methods.`
  Every method's payload, success and refusal goes through
  `Schema.toCodecJson` with `onExcessProperty: "error"`, from
  `WsRpcGroup.requests.get(tag)`; the one stream's item is decoded with
  `DeviceServiceState` imported from `packages/contracts/src/device.ts`,
  because a streaming Rpc's `successSchema` is an opaque `Declaration`.
- That check found and fixed a real difference. Every device error builds
  `message` from a getter, never a field, so the original's RPC puts only the
  declared fields on the wire and the client's own getter says the sentence
  again. The family still carries the text on the value it passes around — the
  host-status detail is read from it — and `device.rs` takes it off on the way
  out. The same reading fixed a second difference: the original sets a failed
  host's detail from `error.reason` only for `DeviceHostUnavailableError` and
  from `error.message` for anything else, so a `DeviceOperationError` no
  longer shows `request_failed` in the Device panel where a sentence belongs.

## Integrator notes

- Route the 11 tags to `services::device::dispatch`, which is already wired in
  `services::route`.
- The device-hub HTTP route serves a screenshot through
  `device_services(state_dir, workspace_root, base_dir).screenshot(host_id,
  device_id)`, which answers the device summary and a whole PNG.
  `DEVICE_HUB_ROUTE_PREFIX` is `/api/device-hub`, which is what the state's
  `hubBasePath` reports.
- The agent's device tools get the daemon to drive a device from
  `agent_endpoint(host_id, device_id)`: its base URL, its token and the id
  that daemon selects the device by. It refuses while agent device access is
  off.
- `base_dir` is the state directory here, as `config.baseDir` is for the
  original; the pinned tool trees go under `<base_dir>/tools/`.

## Remaining gaps

- Every iOS path is tested only through stubs, and off macOS it cannot run at
  all: `platformReason` reports iOS unavailable whatever is on PATH, so
  `xcrun simctl`, serve-sim, the grid start/shutdown and the Xcode 26
  default-display screenshot fallback are covered by unit tests over recorded
  command output, never end to end. The same holds for `avdmanager`, which
  only the hub itself runs.
- Simlock screenshots are not driven: the original takes them through the
  agent-device CLI, and that path is not ported, so `screenshot` answers a
  `DeviceOperationError` for a Simlock device. A Simlock device also exposes
  no agent daemon of this server's, so `agent_endpoint` refuses it.
- There is no HTTP client crate here, so `https://` requests go through
  `curl`. A host without `curl` cannot reach Expo or an https Simlock
  gateway; `http://` is served by the module's own plain-TCP client.
- Windows is not ported: `platform_reason`, the SDK locations and
  `process_alive` have Windows branches, but the SSH host refuses a Windows
  remote as the original does, and nothing here has been run on Windows.
- `environment-id` is read from `state_dir/environment-id` when it exists and
  otherwise falls back to the state directory's path, so an SSH host's remote
  owner directory is stable per state directory rather than per environment
  as the original's config gives it.
