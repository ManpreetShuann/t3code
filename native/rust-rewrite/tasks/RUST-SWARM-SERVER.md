# RUST-SWARM-SERVER: the `server_misc` RPC family

- **ID:** RUST-SWARM-SERVER
- **State:** done, ready for integration (not pushed, no PR)
- **Branch:** `swarm2/server`
- **Base:** `583dc417` ("feat(native): serve the service families over the RPC socket")
- **Methods:** 22 of 22 owned tags served
- **Cargo.toml:** unchanged (no new dependency)

## Changed files

| File | What |
| --- | --- |
| `server/src/services/mod.rs` | Two lines only: `pub mod server_misc;` and one dispatch line before the final `scheduled::dispatch`. |
| `server/src/services/server_misc.rs` | The family seam: the scope table, strict payload decoding per tag, `RpcInvalidPayload` for a payload that does not decode, and the `t3 doctor` compaction command. |
| `server/src/services/server_misc/wire.rs` | Shared encoders: `Schema.Option` (`{_tag}` / `{_tag,value}`), `DateTimeUtc` as ISO-8601 with milliseconds, bounded strings, ids, integers and the float writer that drops an integral fraction. |
| `server/src/services/server_misc/telemetry.rs` | `/proc` sampling (stat, status, io, `/proc/stat` btime, `USER_HZ` 100), the `mergeProcesses` identity and lifecycle model, group aggregation, the sample store, `buildResourceTelemetryHistory` with its bucket and delta-window arithmetic, the legacy backend view and the one-second subscription. |
| `server/src/services/server_misc/usage.rs` | The full `parseRateTable` port (token, speed and context-tier rates, the alias pass and its merge rules, first-party providers), the rate cache on disk and in memory, `refreshUsageRates` and `getUsageSummary` with the three `invalidWindow` details. |
| `server/src/services/server_misc/trace.rs` | The trace-diagnostics aggregator: rotated paths `path.10 … path.1, path`, failure and interruption detection, the streaming-RPC interruption exclusion (34 method names), `insertBounded`, log-level counting, and the `trace-file-not-found` / `trace-file-read-failed` outcomes. |
| `server/src/services/server_misc/http.rs` | A minimal HTTP/1.1 client over `tokio::net::TcpStream` for `http://`, `curl` for `https://`, with a timeout and a chunked-body reader. No TLS dependency was added. |
| `server/src/services/server_misc/npm.rs` | `getNpmRelease`: `npm view --global --json`, the public-registry fallback, the one-minute cache, `toRelease` (object, one-element array or bare version string) and the original's five reason sentences. |
| `server/src/services/server_misc/otlp.rs` | `checkOtlpEndpoint`: the `http/json` empty export per signal, and `Accepted` / `Rejected` / `Unreachable`. |
| `server/src/services/server_misc/secrets.rs` | `checkSecretSource`: the `op://` reference grammar, the provider read from `settings.json`, `op --cache=false read`, and the original's failure detail. The value itself is never returned, logged or stored. |
| `server/src/services/server_misc/tools.rs` | `tools.list`: `mergeProjectMcpServers`, the transport summary (command line or URL, never a secret), `definedBy`, and name order. |
| `server/src/services/server_misc/attachments.rs` | The attachment store: the id grammar, path containment, the pending sweep, upload-URL claims and minting, the pending-only delete, and `persistChatAttachments` with its data-URL rules and deterministic ids. |
| `server/src/services/server_misc/assets.rs` | `assets.createUrl`: every arm of the `AssetResource` union, the resource-dependent scope, the attachment claim written in the schema's own field order, inline-preview and video handling, and the PNG/GIF/WebP/JPEG dimension readers with EXIF orientation. |
| `server/src/services/server_misc/signer.rs` | The 32-byte asset-access signing key under `<state_dir>/secrets` (0700 / 0600, `create_new` + `sync_all` + hard-link publish) and HMAC-SHA256 unpadded base64url signing. |
| `server/src/services/server_misc/activity.rs` | `reportClientActivity`: the scope keys, the TTL ceiling and the per-connection lease cap that drops the least recently updated lease. |
| `server/src/services/server_misc/mcp_apps.rs` | The four `mcpApps.*` payloads, decoded strictly, and the `not-an-app` refusal. |
| `server/tests/services_server_misc.rs` | 27 tests (26 plus one child helper run by its parent), temp directories only. |
| `server/fixtures/server_misc-wire.json` | The 30 pinned reply samples the Node decode accepted. |
| `tools/verify-server-misc.mjs` | The Node decode: every sample against its own method's schema from `WsRpcGroup`. |

Wave 1's `settings` family was read, not edited: `server.getHostResources` and its diagnostics stay there. No `server.*AcpRegistry*`, `server.updateProvider`, `server.refreshProviders` or `provider.*` tag was taken. State on disk stays under `<state_dir>`: `secrets/asset-access-signing-key.bin`, `attachments/`, `usage-model-rates.json`, and `logs/server.trace.ndjson` for reading.

## Methods and behaviour

| Method | Scope(s) | Behaviour |
| --- | --- | --- |
| `server.getProcessResourceHistory` | `diagnostics:read` | The history filtered to the server tree's categories, `processKey` as `pid:startTimeMs`, `cpuSecondsApprox`, the legacy backend buckets, and `health.native.lastError` surfaced as `ProcessDiagnosticsQueryFailedError`. |
| `server.getResourceTelemetryHistory` | `diagnostics:read` | `windowMs` clamped to 1 s…1 h and `bucketMs` to 1 s…the window, the replayed sample preceding the window, aggregate buckets, top processes and health. |
| `server.retryResourceTelemetry` | `environment:maintain`, `diagnostics:read` | Samples now; `accepted` is whether the source reported no error; carries the snapshot. |
| `subscribeResourceTelemetry` | `diagnostics:read` | The snapshot now, then one each second while a subscriber is attached (`sampleIntervalMs` 1000 with one, 0 idle). |
| `server.getUsageSummary` | `diagnostics:read` | The three `invalidWindow` details (backwards window, missing hourly instants, a window over 24 h), then contract version 6 with the pricing block; buckets and sources are empty here (see gaps). |
| `server.refreshUsageRates` | `diagnostics:read` | Forces a rate fetch past the 60-second floor, parses the table, writes `<state_dir>/usage-model-rates.json`, and answers `fresh` / `cached` / `unavailable` with `knownModels`. |
| `server.getTraceDiagnostics` | `diagnostics:read` | Reads the live trace file and its ten backups, oldest first; counts records, parse errors, failures, interruptions and log levels; top spans by count, slowest spans, common and latest failures, latest warning and error logs. |
| `server.reclaimDatabaseSpace` | `environment:maintain` | `DatabaseReclaimError` naming `t3 doctor --base-dir <baseDir>`, which is the original's own first branch when no restart hook is available. |
| `server.reportClientActivity` | `orchestration:read` | Upserts the lease for this connection and client, sweeps expired leases, clamps the TTL to 120 s, caps leases per connection at 16; answers with nothing. |
| `server.getNpmRelease` | `orchestration:read` | npm first, then the public registry; `E404` and a 404 are "no release" (`null`); a bad spec becomes the original's `Invalid release version or track.` |
| `server.checkOtlpEndpoint` | `settings:write` | Posts the signal's empty export; `Accepted{latencyMs}`, `Rejected{status}` or `Unreachable{timedOut}`. No configured endpoint exists in this lane, so no header, and so no credential, is ever sent. |
| `server.checkSecretSource` | `settings:write`, `providers:manage` | `Resolved` only for a configured 1Password provider with an account whose `op read` returns a non-blank value; every other outcome is the original's one `Failed` detail. |
| `tools.list` | `orchestration:read` | The environment's MCP servers merged with the project's overrides, sorted by name, each with its transport summary and switches; `skills` is empty. |
| `attachments.createUploadUrl` | `orchestration:operate` | Sweeps stale pending uploads, allocates a pending id, and mints `/api/attachments/upload/<claims>.<signature>` with a ten-minute expiry. |
| `attachments.delete` | `orchestration:operate` | Deletes a pending upload's file and its sidecar; a stored thread attachment and anything that is not a pending id are left alone. Answers with nothing. |
| `assets.createUrl` | `filesystem:read` or `orchestration:read`, by resource | A stored attachment is signed into `/api/assets/<claims>.<signature>/<name>` with its image dimensions; the workspace, turn-item and favicon arms are the original's typed not-found errors (see gaps). |
| `assets.persistChatAttachments` | `orchestration:operate` | Decodes each base64 data URL, checks the MIME type and size, writes the file under a deterministic id (`sha256(JSON.stringify([threadId, stableKey]))` shaped as a UUID), and answers with the stored attachments or the original's one failure sentence. |
| `mcpApps.callTool` | `orchestration:operate` | `McpAppRequestError{reason:"not-an-app"}` (see gaps); the payload is still decoded strictly. |
| `mcpApps.toolInfo` | `orchestration:read` | As above. |
| `mcpApps.readResource` | `orchestration:read` | As above. |
| `mcpApps.updateModelContext` | `orchestration:operate` | As above. |
| `subscribeAuthAccess` | `access:read` | `AuthAccessStreamError`: this lane keeps no access store (see gaps). |

Every tag checks its scopes before its payload, except `assets.createUrl`, whose scope the resource tag decides, as `requiredScopesForRpcCall` does. The first missing scope in the required list is the one reported, with `requiredScope` mapped through `legacy_parent`. A payload that does not decode fails with `RpcInvalidPayload` naming the method and the field, the seam the other families already use.

## Commands and results

All from `native/rust-rewrite`, with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`, one at a time.

| Command | Result |
| --- | --- |
| `cargo fmt --all` then `cargo fmt --all -- --check` | clean (only this family's files changed) |
| `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` | clean |
| `cargo test --locked -p t3-native-server --test services_server_misc` | 26 passed, 1 ignored (the ignored test is the child the secret-source test runs with the stub `op` on its own PATH) |
| `cargo test --locked -p t3-native-server` | 503 passed, 0 failed, 2 ignored, across 16 binaries (lib 356 + 1 ignored, main 20, `services_server_misc` 26 + 1 ignored, the rest unchanged) |
| `SERVER_MISC_WIRE_OUT=<path> cargo test --locked -p t3-native-server --test services_server_misc replies_match` | 1 passed; writes the live samples for pinning |

Schema decode, from `/home/claude/t3code/packages/contracts` (Node v22.23.5):

```
node --experimental-strip-types --no-warnings \
  /home/claude/w2-server/native/rust-rewrite/tools/verify-server-misc.mjs
```

Result: `Original TypeScript codecs accepted 29 pinned server_misc samples across 22 methods, and 1 invalid-payload sample(s) were shape-checked.` Each sample names its method and whether it is a success or an error; the script takes that method from `WsRpcGroup.requests` in `src/rpc.ts`, decodes the reply with `Schema.toCodecJson` of the method's own success or error schema and `onExcessProperty: "error"`, and asserts the sample round-trips back byte for byte through the same codec. A streaming method's item and failure schemas are read out of its stream declaration, where its own `errorSchema` is `never`.

Tests never touch the network or a real credential: the npm registry, the usage rate table and the OTLP endpoint are a loopback server the test owns, "unreachable" is a port it bound and released, `npm` and `op` are stub shell scripts the test writes, and every file lives in a temp directory. The test-hook variables (`T3_NATIVE_SERVER_TEST_HOOKS=1` with `…_NPM_REGISTRY_URL`, `…_RATES_URL`, `…_NPM_PATH` and `…_NPM_MISSING_SPEC`) are written once, in one place, and are honoured only with the hook flag set, so a stray variable cannot redirect a real server.

## Remaining gaps

- **No HTTP upload or asset route.** `attachments.createUploadUrl` and `assets.createUrl` mint signed, verifiable URLs under `/api/attachments/upload` and `/api/assets`, and the store behind them is implemented, but no Rust HTTP route serves those paths. Adding one means editing `main.rs` and the auth layer, which this lane does not own. A client can mint a URL and cannot yet PUT or GET through it.
- **MCP apps resolve to `not-an-app`.** The original resolves an app through an orchestration turn item (`resolveMcpAppRequest`), not a standalone stdio server, and this lane keeps no turns, so all four methods answer the original's own refusal for a turn item that holds no app. No stub MCP server was spawned, because there is no transport to point it at until the orchestration turn store lands.
- **No access store**, so `subscribeAuthAccess` is a typed refusal rather than a stream of pairing links and client sessions.
- **`reclaimDatabaseSpace` cannot restart this server**, so it answers with the original's instruction to run `t3 doctor` instead of compacting in place.
- **Telemetry has only the native source.** There is no desktop or Electron sidecar reporting in, so `health.desktop` is always `unavailable`, `sidecarVersion` and `sidecarPid` are `None`, only the `server` and `server-child` categories appear, `attribution.entries` is empty and `speedLimitPercent` is `None`. Power reports `node-linux` with the AC line from `/sys/class/power_supply/*/online` and `unknown` for everything else.
- **Usage has no transcripts.** Pricing, the rate table and the window validation are real; `buckets`, `sources` and `accessRequests` are empty until a provider transcript store exists in Rust. `knownModels` can differ from the original where a reseller's conflicting rate would null an alias.
- **`tools.list` reports no skills** and no thread-level tool overrides: a thread's switches are read as the project's, since this lane keeps no thread store.
- **`checkSecretSource` does not refresh the provider registry** after a readable secret; provider refresh belongs to another lane.
- **The asset claim JSON is written field by field** in the schema's own order, rather than through Effect's encoder, so the signed payload matches the original's byte for byte; a field added upstream would need the same hand-written order.
- **The HTTP client is minimal**: one request per connection, no proxy, no keep-alive, and only enough chunked decoding for a registry manifest. `https://` goes through `curl`, since the crate has no TLS dependency and this is a shared, disk-constrained machine.
- **`RpcInvalidPayload` has no original schema.** It is the port's seam marker for a payload the RPC framework itself would have rejected, so the Node check shape-checks that one sample instead of decoding it.
