# RUST-SWARM-FILES: files RPC family

- ID: RUST-SWARM-FILES
- Owner: swarm worker (Claude subagent), branch `swarm/files`
- State: **ready for review**
- Base SHA: e3ecbca9
- Scope: `server/src/services/files.rs` and `server/src/services/files/`, against the
  pinned original in `apps/server/src/workspace/*`, `apps/server/src/editor/*`,
  `apps/server/src/ws.ts` and `packages/contracts/src/{project,filesystem,editor}.ts`.

## Changed files

- `server/Cargo.toml`: new dependencies `ignore = "0.4"`, `globset = "0.4"`, `regex = "1"`
  (all from the ripgrep family, the walker and matchers the original's fff index uses).
- `Cargo.lock`: lock entries for the three crates.
- `server/src/services/files.rs`: method table, payload decode, scope check, dispatch.
- `server/src/services/files/`
  - `wire.rs`: payload decode and the error builders.
  - `paths.rs`: the served-root boundary.
  - `fs_ops.rs`: read, write and metadata.
  - `entries.rs`: walker, list, ignored files, search and browse.
  - `ranking.rs`: fff/frizbee fuzzy scoring and ICU-like collation.
  - `contents.rs`: content search.
  - `git.rs`: bounded git runner.
  - `editor.rs`: editor launcher.
- `server/tests/services_files.rs`: 9 integration tests (temp dirs only).
- No edits to `services/mod.rs`, `lib.rs`, `main.rs`, `auth/rpc.rs` or other modules.
  `services/mod.rs` already declares `pub mod files`.

## Methods

| Method | Scope | Status |
| --- | --- | --- |
| projects.listEntries | filesystem:read | implemented: one directory level, git check-ignore with nested repos and submodules |
| projects.listIgnoredFiles | filesystem:read | implemented: `git ls-files --others --ignored --exclude-standard`, 200 cap, query filter |
| projects.searchEntries | filesystem:read | implemented: fff-ranked fuzzy search over a per-request walk, plus paths inside gitignored nested worktrees |
| projects.searchContents | filesystem:read | implemented: native regex over the same index |
| projects.readFile | filesystem:read | implemented: 1 MiB cap with truncation, BOM strip, binary refusal, allowMissing |
| projects.writeFile | filesystem:write | implemented: creates parents, refuses `.git` and paths outside the root |
| filesystem.browse | filesystem:read | implemented: `~`, `./` with cwd, Windows-path refusal, hidden-prefix rule, numeric collation |
| filesystem.getMetadata | filesystem:read | implemented: 64-path batch, file/directory/other/null, mime sniff for extensionless files |
| shell.openInEditor | orchestration:operate | implemented for Linux and macOS command editors and the file manager; the host is injected |
| projects.ensureScratch | orchestration:operate | left out: needs the orchestration project store. Returns `OrchestrationDispatchCommandError`, never a fake success |

### Behavior notes

- Order matches the original: decode the payload, then check the scope, then run the handler.
  - A malformed payload for an owned tag gets that method's tagged error, with `message` "Invalid payload: ...".
  - shell.openInEditor declares no message field, so the reason goes in `editor`.
  - A missing scope returns `services::missing_scope(scope)`. Unowned tags return `None`.
- Boundary (deviation): every path must resolve, after following links, inside `workspace_root` and outside `state_dir`.
  - Outside paths answer as the original answers for missing ones: not found, an empty listing, or null metadata.
  - readFile and writeFile answer `workspace_path_outside_root` there, like the original's `isServerInternalPath`.
- Walker: `ignore::WalkBuilder` with `.gitignore`, `.git/info/exclude` and the global excludes; no parent ignore files.
  - Non-git roots skip the original's 15 heavy folders and hidden entries.
  - `.git` is always skipped.
  - Links are kept only when they resolve inside the root.
  - Limits: 250k entries or 15 s, either sets `truncated`. The index keeps 25k entries.
- Ranking ports frizbee's Smith-Waterman: same constants, typo budget, filename and directory bonuses, special entry files, mtime-then-path ties.
- Content search limits: 100 lines per file, 512 UTF-16 units per line, 10 MiB per file.
  - A NUL byte in the first 8000 bytes marks a file as binary.
  - A 5 s or 4 MiB output budget sets `truncated`.
  - An invalid regex falls back to a literal search and reports `regexFallbackError`.
- Git runs:
  - `GIT_CEILING_DIRECTORIES` is set above the served root, along with `LC_ALL=C`, `GIT_TERMINAL_PROMPT=0` and `GIT_OPTIONAL_LOCKS=0`.
  - `kill_on_drop` is on, with a 10 s timeout and an output cap.
  - Only the spawned child is ever killed.
- Editor launches:
  - Children run detached in their own process group, with `ELECTRON_RUN_AS_NODE` removed.
  - Probes time out after 2 s.
  - Tests and the dump use a fake host, so they launch nothing.

## Commands and results (run from `native/rust-rewrite` unless noted)

- `cargo fmt --all --check`: clean.
- `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings`: clean
  (three lints fixed on the first run).
- `cargo test --locked -p t3-native-server`: 349 passed, 1 ignored. The baseline was 322 passed, 1 ignored.
  - The 27 new tests are 18 unit tests in `services/files/*` and 9 integration tests in `tests/services_files.rs`.
- Schema decode, strict (`onExcessProperty: "error"`) against the original contracts:
  - Dump the Rust replies: `cd /tmp/files-dump && CARGO_TARGET_DIR=<worktree>/native/rust-rewrite/target cargo run --offline -q > /tmp/files-schema/rust-replies.ndjson`.
    The dump harness is a path dependency on this crate; it uses temp dirs and a fake editor host.
  - Decode: `cd /home/claude/t3code/packages/contracts && node --experimental-strip-types --no-warnings /tmp/files-schema/decode.mts /tmp/files-schema/rust-replies.ndjson`.
  - Result: `decoded 45, failed 0, known gaps 1`.
  - Per-method replies, as success/failure counts:

    | Method | Success | Failure |
    | --- | --- | --- |
    | listEntries | 2 | 4 |
    | listIgnoredFiles | 1 | 1 |
    | searchEntries | 2 | 2 |
    | searchContents | 2 | 2 |
    | readFile | 3 | 7, including the auth error |
    | writeFile | 1 | 3 |
    | browse | 2 | 4 |
    | getMetadata | 1 | 0, plus 1 known gap |
    | ensureScratch | 0 | 1 |
    | openInEditor | 1 (Void) | 6 |

  - The known gap is getMetadata's malformed-payload reply. Its contract error union is only `EnvironmentAuthorizationError`.
  - The test `pinned_fixture_matches_the_decoded_shapes` pins the same readFile success and listEntries error JSON.
- Ranking against fff 0.11 (`@ff-labs/fff-node`, the original's index) on `apps/server`: 1847 files, 31 queries.
  - Matched totals: 31/31. Same top result: 28/31. Top-8 overlap: 92.3%.
  - The differences are ties that fff breaks by mtime and index order.
  - Command: `node /tmp/files-schema/fff-rank.mjs <dir> <queries...>`, compared with `/tmp/rank-oracle`, which runs this crate's `ranking.rs`.

## Remaining gaps and deviations

- projects.ensureScratch is left out until the orchestration project store exists.
- Search walks per request, with no watched index. It has no frecency or git-status boosts, and its query syntax is a subset of fff's (`!neg`, `*.ext`, globs, `dir/`, paths).
- Content search uses Rust regex, so PCRE lookaround is not available. Its time budget is 5 s; the original uses fff's 250 ms grep budget, then git grep with a 30 s timeout.
- Ignore files above `cwd` are not read. `GIT_CEILING_DIRECTORIES` stops git discovery above the served root.
- The editor launcher does not cover macOS app-bundle lookup, JetBrains Toolbox scripts, WSL and Windows paths, the systemd graphical environment, or Kiro IDE detection.
- Seam gaps for the integrator:
  - The original answers a malformed payload with a defect; the seam has no defect variant, so it sends tagged errors. getMetadata's reply, `FilesystemGetMetadataInvalidPayload`, cannot decode as its contract error.
  - `missing_scope` sets `requiredScope` equal to the permission. The original maps it through `legacyParents`.
  - The Void success of shell.openInEditor goes out as `null`.
  - There are no streams and no per-connection state in this family.
