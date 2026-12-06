# RUST-SWARM-MISC: the `misc_ops` RPC family

- **ID:** RUST-SWARM-MISC
- **State:** done, ready for integration (not pushed, no PR)
- **Branch:** `swarm3/misc`
- **Base:** `86a945cb` ("feat(native): route the wave 2 service families")
- **Methods:** 16 of 16 owned tags served
- **Cargo.toml:** unchanged (no new dependency)

## Changed files

| File | What |
| --- | --- |
| `server/src/services/mod.rs` | Two lines only: `pub mod misc_ops;` and one dispatch line before the final `scheduled::dispatch`. |
| `server/src/services/misc_ops.rs` | The family seam: the scope table (including the two methods whose scopes the payload decides), strict payload decoding per tag, `RpcInvalidPayload` for a payload that does not decode, `containsSecretReference`, and `<baseDir>` from the state directory. |
| `server/src/services/misc_ops/wire.rs` | Shared decoders and encoders: `Schema.Struct({})`, `TrimmedNonEmptyString`, ids, provider slugs, bounded strings, integers, literals, and `IsoDateTime` as ISO-8601 with milliseconds. |
| `server/src/services/misc_ops/settings_read.rs` | The three settings keys this family reads, straight from `<state_dir>/settings.json`, with `resolveProviderInstanceEnabled`, `DEFAULT_DISABLED_PROVIDER_DRIVERS`, the `findLast` environment lookup and `expandHomePath`. |
| `server/src/services/misc_ops/projects_read.rs` | Read-only `listShells()`: the live rows of `<state_dir>/workspace/projects.json`, which is where this server keeps its projects. Nothing here writes. |
| `server/src/services/misc_ops/paths.rs` | `normalizeProjectPathForComparison`, `normalizeForWorktreeMatch`, `isT3ManagedWorktree`, and `path.resolve`'s lexical normalisation. |
| `server/src/services/misc_ops/git_remote.rs` | `isBareGitConfig`, `parseOriginUrlFromGitConfig` (with Git's own line continuation, quoting, comment and boolean rules), `normalizeGitRemoteUrl` / `parseGitRemoteRepository` with `canonicalRepositoryPath`, `repositoryPathFromRemoteUrl`, and `parseGitfileTarget`. |
| `server/src/services/misc_ops/sessions.rs` | The transcript scan: provider homes per instance, the Claude / Codex / Pi discovery walks with their operation budgets and redistribution, `selectMetadataTranscripts`, the bounded `readCwd` with its byte, operation and record budgets, `extractCwd`, Codex's `state_5.sqlite` project roots, `projectCwd`, the git identity walk (`.git` dir, gitfile, linked worktree, commondir, bare), `resolveDirectoryProjects`, the candidate merge and sort, and the import's two typed refusals. |
| `server/src/services/misc_ops/relay.rs` | The cloudflared client: the pinned version and minimum, the override, managed and PATH candidates, `<exe> version` probing, and the install's stages, pinned asset checksums, extraction and atomic activation. |
| `server/src/services/misc_ops/threads.rs` | The payloads and typed refusals of the guest link, the secret and feedback cards and the four handoff methods. |
| `server/src/services/misc_ops/update.rs` | The self-update payloads (`targetVersion`, the `latest` / `nightly` channel, `targetDatabaseMigration`, `stageOnly`), the commit payload, and the original's two `ServerSelfUpdateError` reasons. |
| `server/src/services/misc_ops/text_generators.rs` | `listTextGeneratorModels` up to the provider call: the payload, the saved generator, `mergeRedactedKey` with the `••••••` placeholder, the generator label, and the missing-generator and unresolved-secret details. |
| `server/src/services/misc_ops/triage.rs` | `prepareTriage`: the session directory's name, `buildTriageContext`, `buildTriageSeedPrompt`, and `serializeComposerFileLink` with its markdown destination encoding. |
| `server/src/services/misc_ops/assets/triage-playbook.md` | `TRIAGE_PLAYBOOK`, unescaped from `triagePrompt.ts`; `diff` against `.github/triage/PLAYBOOK.md` is identical (8722 bytes). |
| `server/src/services/misc_ops/host.rs` | `process.platform`, `process.arch`, the home directory and the OS release, as Node reports them. |
| `server/tests/services_misc_ops.rs` | 24 tests, temp directories only. |
| `server/fixtures/misc_ops-wire.json` | The 26 pinned reply samples the Node decode accepted. |
| `tools/verify-misc_ops.mjs` | The Node decode: every sample against its own method's schema from `WsRpcGroup`. |

Other families' files were read, not edited. `settings.rs`'s store and `workspace.rs`'s `worktree_container` are private modules, so this family reads `settings.json` and parses a gitfile itself rather than reaching into them. No `provider.*`, `server.*AcpRegistry*`, `server.updateProvider` or `server.refreshProviders` tag was taken. State on disk stays under `<state_dir>`: only `triage/<session>/` is written; everything else in this family reads.

## Methods and behaviour

| Method | Scope(s) | Behaviour |
| --- | --- | --- |
| `agentSessions.scan` | `orchestration:read` | The full local scan: every enabled Claude, Codex and Pi instance's home (its own `homePath`, else its `CLAUDE_CONFIG_DIR` / `CODEX_HOME` / `PI_CODING_AGENT_*` environment, else the default), deduplicated by directory identity; the three discovery walks, newest first, under one operation budget per source that starved homes rescan with; a round-robin cap of 5000 transcripts per source; a bounded prefix read per transcript for its `cwd` (8 KiB chunks, at most 1 MiB, 1000 records, with per-source byte, operation and record budgets); a Codex rollout a subagent owns is dropped; a chat left in a scratch folder takes its project root from `state_5.sqlite`; each directory is resolved to a project, a linked worktree counting toward its main checkout, with `remoteKey` and `repository` from the repository's `origin`; candidates are merged by project identity, matched against the projects that exist, and sorted newest first then by path. `truncated` is set when any budget ran out. |
| `agentSessions.import` | `orchestration:operate` | `AgentSessionImportProjectNotFoundError` for a project that does not exist, then `AgentSessionImportProjectChangedError` when `expectedWorkspaceRoot` is not the project's root (compared as the original normalises paths), then `AgentSessionScanError{operation:"read-projects"}` (see gaps). |
| `guestShare.create` | `access:write`, `orchestration:read` | `GuestShareCreateError`: `disabled` while `guestSharingEnabled` is off, `connect_unavailable` when it is on, which are the original's own first two branches (see gaps). |
| `cloud.getRelayClientStatus` | `relay:read` | The override, then the pinned managed version, then older managed versions, then PATH; each probed with `<exe> version` and accepted only at 2026.10.3 or newer. Otherwise `missing`, or `unsupported` on a platform with no pinned asset. |
| `cloud.installRelayClient` | `relay:write` | Streams `checking`, `waiting_for_lock`, `downloading`, `verifying`, `installing`, `validating`, `activating` and then the status; downloads the pinned asset, checks its SHA-256, extracts, pins the version and activates by rename. An override that cannot serve, an unsupported platform, a failed download, a checksum mismatch or a failed validation is the original's `RelayClientInstallFailedError` reason. |
| `secrets.answerRequest` | `orchestration:operate` (+ `providers:manage` for a `reference` answer) | Decodes the whole answer union (a single secret, one value per field, a decline, or a provider reference with its slug, 1024-character and one-line checks), then `SecretRequestError{reason:"not_found"}` (see gaps). The secret itself is never logged, stored or echoed. |
| `agentFeedback.answerRequest` | `orchestration:operate` | Decodes `send` / `decline` and `includeConversation`, then `AgentFeedbackRequestError{reason:"not_found"}` (see gaps). |
| `threadHandoff.options` | `orchestration:read` | `ThreadHandoffError{reason:"not_found", message:"The thread was not found."}` (see gaps). |
| `threadHandoff.start` | `orchestration:operate` | As above, after decoding `threadId`, `environmentId`, `projectId` and `turnItemId`. |
| `threadHandoff.adopt` | `orchestration:operate` | As above. |
| `threadHandoff.cancel` | `orchestration:operate` | As above. |
| `server.updateServer` | `environment:maintain` | `ServerSelfUpdateError` naming `t3 service install`, which is the original's own branch when no self-update capability is available (see gaps). |
| `server.updateServerWithProgress` | `environment:maintain` | The same refusal, so the client gets an error rather than a progress stream. |
| `server.commitDesktopUpdate` | `environment:maintain` | `ServerSelfUpdateError`: "This server cannot commit a desktop app update.", the original's `!available` branch. |
| `server.listTextGeneratorModels` | `settings:write` (+ `providers:manage` when the payload holds a secret reference) | Decodes the generator and its config (the kind, the label, a `baseUrl` checked for length, scheme, credentials, query and fragment, and an inline key or a provider reference), merges a redacted key with the saved one for the same base URL, and answers the original's detail for a generator that no longer exists or a secret it cannot read. Listing over HTTP is Dot's lane (see gaps). |
| `server.prepareTriage` | `orchestration:operate` | Writes `<state_dir>/triage/<iso>/context.md` and `triage-playbook.md` and answers `{prompt}` as a composer file link, exactly as the original spells it. The context names the database, settings, log, cache and secrets paths and the client the user started from. |

Every tag checks its scopes before its payload, except the two the original decides from the payload itself: `secrets.answerRequest`, where a `reference` answer adds `providers:manage`, and `server.listTextGeneratorModels`, where a secret reference in the payload does. The first missing scope in the required list is the one reported, with `requiredScope` mapped through `legacy_parent`. A payload that does not decode fails with `RpcInvalidPayload` naming the method and the field, the seam the other families already use.

## Commands and results

All from `native/rust-rewrite`, with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`, one at a time.

| Command | Result |
| --- | --- |
| `cargo fmt --all` then `cargo fmt --all --check` | clean |
| `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` | clean |
| `cargo test --locked -p t3-native-server --test services_misc_ops` | 24 passed |
| `cargo test --locked -p t3-native-server` | 557 lib + 20 main + 24 this family + the other binaries, 0 failed. Two other families' tests (`acp_process::tests::verifies_text_turn_over_a_disposable_child_in_both_protocol_generations` and `services_server_misc::resource_telemetry_history_summarizes_the_sampled_window`) each failed once under load and passed on their own; both are timing-dependent and neither touches this family. |

Schema decode, from `/home/claude/w3-misc/packages/contracts` (Node v22.23.5):

```
node --experimental-strip-types --no-warnings \
  /home/claude/w3-misc/native/rust-rewrite/tools/verify-misc_ops.mjs
```

Result: `Original TypeScript codecs accepted 26 pinned misc_ops samples across 16 methods, and 1 invalid-payload sample(s) were shape-checked.` Each sample names its method and whether it is a success or an error; the script takes that method from `WsRpcGroup.requests` in `src/rpc.ts`, decodes the reply with `Schema.toCodecJson` of the method's own success or error schema and `onExcessProperty: "error"`, and asserts the sample round-trips back byte for byte. A streaming method's item and failure schemas are read out of its stream declaration. The check caught two mistakes worth naming: `requiredScope` is itself a permission literal, not a bare parent, and the two import errors carry only `projectId`, because their `message` is a getter. `services_misc_ops.rs` then reproduces every sample whose reply holds no temp path and no clock reading, so the pinned samples are what the family answers and not only what the schema allows.

Tests never touch the network and never update anything real: the agent transcripts are synthetic files under a temp `HOME`, the relay client is a stub shell script this test writes (`cloudflared version …`), the install path is exercised with that stub already in place so nothing is downloaded, the update methods run no command because this server has no managed service to update, and every file lives in a temp directory. `HOME`, `PATH` and `T3CODE_CLOUDFLARED_PATH` are process-wide, so the tests that set them hold one mutex and restore `HOME` afterwards.

## Remaining gaps

- **No orchestration engine, so six methods are typed refusals.** `threadHandoff.options` / `.start` / `.adopt` / `.cancel`, `secrets.answerRequest` and `agentFeedback.answerRequest` all need a thread and a pending turn item. Each answers the original's own first branch for a thread or request it cannot find, after decoding the payload strictly, so a client sees the same typed error it would see for a thread that has gone.
- **`agentSessions.import` stops before the import.** The project lookup and the changed-directory check are real; replaying transcripts into threads needs the orchestrator, the event sink and the provider adapter registry, so past those checks the method answers `AgentSessionScanError{operation:"read-projects"}`, the error the original's own project read maps to and the only "cannot read the store" error in this method's declared union. `recentThreads`, the transcript parser it streams and the Codex rewind-prefix reader are not ported.
- **The scan reads no import records.** The original skips the metadata read for a transcript it has already imported unchanged, taking the cwd from `ProviderSessionRuntimeRepository`. That repository is the orchestration store, so every selected transcript is read here. It costs budget; the cwd it finds is the same.
- **Compressed Codex rollouts need the `zstd` executable.** The original decompresses in process with `node:zlib`. This workspace has no zstd crate, and adding one would change `Cargo.toml`, so a `.jsonl.zst` rollout is read through `zstd -dc` when the host has it and skipped when it does not.
- **`guestShare.create` cannot mint a link.** The original needs the managed tunnel and the thread's access store; this lane has neither, so the two refusals above are as far as it goes.
- **The server cannot update itself.** Resolving a self-update capability reads `T3_SERVICE_LAUNCHER_CONTEXT` over the Node IPC channel a launcher opens, which does not exist for this server, so the capability is `none` and both update methods answer the original's instruction to install the background service. No update command is ever run.
- **`server.listTextGeneratorModels` does not list.** Both of the original's drivers list models over HTTP from the provider, which is Dot's lane; there is no static catalogue to port. Everything up to the request is ported, including the redacted-key merge, and a reachable generator answers "Couldn't reach {label}. Check the base URL and your connection."
- **`prepareTriage` writes no source clone.** The original can clone the repository into `<baseDir>/source` in the background; that section of the context is left out, which is a shape `buildTriageContext` already allows, so nothing in a test reaches the network. The Node version line reads "not a Node runtime (native server)".
- **Git files are read directly.** The original reads them through a `cat` child with a deadline, because a blocked `open()` pins a libuv pool thread it cannot interrupt. Rust has no such pool, so these are plain reads with the same 1 MiB cap, and the "blocked path" retry table is not needed.
- **`remoteKey` ports the fallback only.** `sourceControlDefinitions.repositoryKeyFromRemote` asks each host definition for its own spelling before falling back to `normalizeGitRemoteUrl`. No definition in the original implements that hook today, so only the fallback is ported; a host that starts spelling keys differently would have to be added to `git_remote.rs`.
- **`RpcInvalidPayload` has no original schema.** It is the port's seam marker for a payload the RPC framework itself would have rejected, so the Node check shape-checks that one sample instead of decoding it.
