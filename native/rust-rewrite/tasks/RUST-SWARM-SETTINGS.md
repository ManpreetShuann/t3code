# RUST-SWARM-SETTINGS: settings family

- **Owner:** settings worker (swarm)
- **State:** ready for review
- **Branch:** `swarm/settings`
- **Base SHA:** `e3ecbca9`

## Changed files

- `server/src/services/settings.rs`: family `dispatch`, payload decoding, scope checks.
- `server/src/services/settings/` (new):
  - `store.rs`: `settings.json` read (lenient JSON, defaults filled), sparse atomic write, cloud speech secrets in `secrets/`, redaction for clients.
  - `update.rs`: patch decoding, `requiredScopesForServerSettingsPatch`, the locked update cycle.
  - `patch.rs`, `background.rs`: `applyServerSettingsPatch` and the background-activity helpers.
  - `json_schema.rs`: a validator for the JSON Schema generated from the original schemas.
  - `keybindings.rs`: upsert and remove over `keybindings.json`.
  - `host.rs`, `processes.rs`, `storage.rs`, `runtime_limits.rs`: the other methods.
  - Pinned data generated from the original with Node: `default-server-settings.json` (encoded `DEFAULT_SERVER_SETTINGS`), `server-settings.schema.json` and `client-server-settings-patch.schema.json` (`Schema.toJsonSchemaDocument(Schema.toCodecJson(...))`), and `default-keybindings.json` (`DEFAULT_KEYBINDINGS`, the same 93 rules as `keybinding_config.rs`).
- `server/tests/services_settings.rs` (new) and `server/fixtures/services-settings-samples.json` (new, the pinned wire samples).
- `server/Cargo.toml`: rustix gets the `process` feature, for `kill_process`. No new crates, and `Cargo.lock` is unchanged.

`keybinding_config.rs` is reused read-only. `services/mod.rs`, `lib.rs`, `main.rs` and `auth/rpc.rs` are not edited.

## Methods

| Method | Scope | Behavior |
| --- | --- | --- |
| `server.getSettings` | `orchestration:read` | Reads `<state>/settings.json` over the defaults. Missing keys and nulls take the default, except `sidebarAutoSettleAfterDays`. Persisted `responseStreamingMode: "token"` reads as `"paragraph"`, and `idleCompaction`/`compactIdleThreads` are derived. A file that cannot be decoded gives the original's restricted defaults. A secret typed into the file moves to `secrets/voice-cloud-*.bin`. Secrets come back as the redaction marker. |
| `server.updateSettings` | from the patch, as in the original | Decodes the patch: unknown keys are dropped, `TrimmedString` fields are trimmed, and anything invalid is `RpcInvalidPayload`. Under a per-state-dir lock it applies the patch, normalizes the result, persists the secrets and writes the sparse file. An undecodable file gives `ServerSettingsError` `read-file` and is left untouched. |
| `server.upsertKeybinding` / `server.removeKeybinding` | `settings:write` | The original identity rules: rules compare by parsed shortcut and `when`. Inherited defaults are saved alongside a new rule. The 255-slot limit gives the "Not enough room…" error. Undecodable entries are written back unchanged. A malformed file gives `KeybindingsConfigParseError` "expected JSON array". The result is the resolved `{keybindings, issues}`. |
| `server.getHostResources` | `orchestration:read` | Linux: `/proc/stat` over 200 ms, respecting CPU affinity. Memory comes from `/proc/meminfo`, with cgroup v2 `cpu.max` and `memory.max` caps. Disk comes from `statvfs` of the state dir. The snapshot is cached for 5 s. Elsewhere CPU use is null and memory is 0. |
| `server.getProcessDiagnostics` | `diagnostics:read` | This server's descendant processes from `/proc`: CPU % over 200 ms, `VmRSS`, start time, status, cmdline (4096 chars). The original field layout is kept (`depth - 1`, `pgid` None). Elsewhere the list is empty with an error message. |
| `server.signalProcess` | `environment:maintain` | Refuses the server's own PID. Signals (SIGINT/SIGKILL) only a current descendant whose PID **and** start time match, and refuses every other PID. Messages match the original. |
| `server.getDatabaseStorage` (stream) | `orchestration:read` | Opens `<state>/statev2.sqlite` read-only and reads the page and auto-vacuum PRAGMAs. The command is `t3 doctor --base-dir <shell-quoted base>`. Null unless the state dir is `<base>/userdata`, as in the original, or when there is no database. The database is re-read every 60 s and changes are pushed. `canReclaim` is false because nothing can restart this server. |
| `server.getStorageCleanupReport` (stream) | `orchestration:read` | The latest report (null before the first run), then each new one. |
| `server.runStorageCleanup` | `settings:write` | Removes expired top-level `browser-artifacts/*` files and expired rotated logs (`*.log.N`, `*.ndjson.N`) under `logs/`, using the retention days in settings. Symlinks are never followed. Runs one at a time. Builds the original report. |
| `server.getProviderRuntimeModeLimits` | `orchestration:read` | Claude instances only. `auto` is limited by `project-settings` when `<cwd>/.claude/settings.json` or `settings.local.json` disables it. Only folders inside the workspace are read. |

### Left out

- `server.getUsageSummary` (dispatch returns `None`): the original's UsageService scans provider logs in the user's home and needs a pricing catalog. That is outside this family's file boundary.
- `server.getTraceDiagnostics`, `server.getResourceTelemetryHistory`, `server.getProcessResourceHistory` (optional, not done): the native server writes no trace file, and the two histories need a background sampler that keeps history for the life of the process.

## Integrator notes

- An undecodable payload on an owned tag returns `Dispatch::Failure({"_tag": "RpcInvalidPayload", "reason": "InvalidPayload", "method", "message"})`. The original rejects it in the RPC layer, so map this tag onto that rejection.
- Streams: `server.getDatabaseStorage` and `server.getStorageCleanupReport`. Their background tasks stop when the receiver is dropped.
- There is no per-connection state. The settings and keybindings write locks, the cleanup report channel and the host snapshot cache are process-wide and keyed by path.
- Redaction assumes a client without the `secretReferences`/`httpUsageLimitSources` capabilities, because `ServiceContext` carries none. Pass the capabilities through to serve newer clients their references.
- The existing fixture `server.getSettings` arm in `auth/rpc.rs` is untouched.

## Commands and results (from `native/rust-rewrite`)

- `cargo fmt --all`: clean.
- `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings`: exit 0.
- `cargo test --locked -p t3-native-server`: 353 passed, 1 ignored. The baseline was 322 passed, 1 ignored. The new tests are 15 unit tests in `services::settings::*` and 16 integration tests in `services_settings`.
- Wire decode with the original contracts (Node v22.23.5). The script is outside the repo; it decodes each sample with `Schema.decodeUnknownSync(Schema.toCodecJson(schema))(value, {onExcessProperty: "error"})` and re-encodes it to compare:
  - `T3_SETTINGS_SAMPLES_OUT=/tmp/settings-schema/samples.json cargo test --locked -p t3-native-server --test services_settings wire_samples`
  - `cd /home/claude/t3code/packages/contracts && node --experimental-strip-types /tmp/settings-schema/decode.mts /tmp/settings-schema/samples.json`
  - Result: `ALL DECODED`. All 16 checks pass, and every one re-encodes identically. The checks cover every implemented method's response (`DatabaseStorageStatus` both as a value and as `null`, and `signalProcess` both signalled and refused) plus the `ServerSettingsError`, `KeybindingsConfigParseError` and `EnvironmentAuthorizationError` error shapes.
  - Negative check: an extra key in the host snapshot and an empty Some message in `signalProcess` both fail the decode.
  - The same samples, with temp paths renamed, are pinned in `server/fixtures/services-settings-samples.json`. `wire_samples_match_the_pinned_fixture` asserts that the live output has the same keys and JSON kinds.

## Gaps and deviations

- **Secret-bearing groups:** `providerInstances`, `sourceControlHosts`, `usageLimitSources`, `textGenerators`, `secretProviders`, `mcpServers` (top-level and per project), the device host lists and `providerInstanceMutation` are refused with `ServerSettingsError` `normalize` "… is not supported by the native server yet."
  - The secret store and managed-policy vetting for these groups are not ported.
  - Redaction still covers them when they are present in the file.
- **Secret rollback:** secret files are written before `settings.json`, with no rollback if that write fails. The original rolls back.
- **Key order:** `serde_json` sorts keys, so `settings.json` keys come out alphabetical. `keybindings.json` keeps the original field order for decoded rules.
- **Migrations not run:**
  - legacy provider and source-control migration
  - folding project settings from the database
  - `LATE_DEFAULT_KEYBINDINGS` startup sync
  - file watching and change streams
  - automatic hourly cleanup sweeps and worktree cleanup (needs the orchestration projections)
  - provider-log cleanup for deleted threads
  - database compaction and reclaim
- **Validation:** patch validation uses the generated JSON Schema, which cannot check regex patterns. Fields restricted by a pattern accept any string.
- **Runtime mode limits:** the user, managed, remote and launch-argument Claude settings sources are not read, because they live outside the workspace and state dir.
- **Host and process data:** both read only `/proc` and `/sys/fs/cgroup`, which are read-only system metrics. Off Linux they are reduced.
