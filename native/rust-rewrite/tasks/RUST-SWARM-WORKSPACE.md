# RUST-SWARM-WORKSPACE: the workspace, project and clone RPC family

- **ID:** RUST-SWARM-WORKSPACE
- **State:** done, ready for integration (not pushed, no PR)
- **Branch:** `swarm2/workspace`
- **Base:** `583dc417` (`583dc417` — `feat(native): serve the service families over the RPC socket`)

## Changed files

| File | What |
| --- | --- |
| `server/src/services/workspace.rs` | Route table (scope, error union), strict payload decoding for all 16 methods (including the `ProjectMutation` union, `ProjectIconOverride`, `ProjectScript`, `ModelSelection`/`ProviderOptionSelections`, `ProjectAddedFolders`, `ThreadWorkspaceDestination`, `ProjectCloneStartInput`), the tagged-error builders and `dispatch`. |
| `server/src/services/workspace/paths.rs` | `expandHomePath`, `path.resolve`, lexical folding, `realPath`, `isWithinRoot`, `DateTime.formatIso` (millisecond UTC), `clampText` and `boundedName` in UTF-16 units. |
| `server/src/services/workspace/git.rs` | Git runner for this family: argv only, no shell, repository-selector env removed, `GIT_TERMINAL_PROMPT=0`, `GIT_OPTIONAL_LOCKS=0`, `LC_ALL=C`, 1,000,000-byte cap. `clone` streams stderr split on `\r` and `\n`, so each progress redraw is one line. |
| `server/src/services/workspace/t3file.rs` | `fromLenientJson` (comments and trailing commas) and `parseT3ProjectFile`: a file that does not parse, or whose `worktreeLayout` is wrong, is refused whole. |
| `server/src/services/workspace/folders.rs` | `WorkspaceFolders`: `classify`, `ownsHistory`, `childFolders`, `parseGitmodulesPaths` (Git's config value syntax), `.code-workspace` reading, `scanFolders`, `discoverFolders`, `mergeProjectFolders`, `projectFolders`, and the folder list with the `hasCommits: false` probe. |
| `server/src/services/workspace/store.rs` | The project store at `<state_dir>/workspace/projects.json` (rows plus one receipt per `commandId`), with `normalizeWorkspaceRoot`, `normalizeTrackedFolders`, `planProjectCommand`'s three rejections, create/update/delete and the `Project` projection. One async lock per state directory. |
| `server/src/services/workspace/worktree_container.rs` | `makeIsWorktreeContainer`: gitfile target, bare repository, unborn HEAD with no index, and `worktree list --porcelain -z` for a linked worktree strictly inside the folder. |
| `server/src/services/workspace/layout.rs` | `LayoutCommandApprovals` at `<state_dir>/workspace/layout-approvals.json` (sha256 of the exact command text), `workspace.layoutCommands`'s projection, and the task-folder records at `<state_dir>/workspace/task-folders.json` with `findContaining`. |
| `server/src/services/workspace/clone.rs` | `ProjectCloneTracker`: the snapshot list and its sequence, `gitCloneProgress` parsing, the LFS poll, the 20 s stall window, the 30 s done retention, cancel/retry/discard, `prepareDestination`, `discardClone`, `redactRemoteUrl` and `redactUrlCredentials`. |
| `server/src/services/workspace/named.rs` | `ManagedProjectFolders.createNamedProject`: folder name folding, the atomic folder claim, `git init` + README + `assets/icon.svg` + first commit, and registration under `named-project:<id>`. |
| `server/src/services/mod.rs` | Two lines: `pub mod workspace;` and the dispatch call before `scheduled::dispatch`. |
| `server/tests/services_workspace.rs` | 43 behavior tests, temp dirs only; clone tests build a local bare repository and clone it over `file://`. |
| `server/tests/fixtures/workspace_wire_samples.json` | The 21 pinned samples the Node decode accepted. |
| `tools/verify-workspace-wire.mjs` | Decodes those samples (plus 4 inline replies the samples cannot reach) with the original's own schemas, and refuses 8 negative controls. |

Read-only: `native_project_store.rs` / `native_project_store_sql.rs` (app-owned SQLite metadata, a different model), `local_workspace.rs` (a bounded `openat2` source preview) and `workspace_api.rs` (a loopback HTTP read mode) were read and share no helper with the original's semantics, so nothing was reused and nothing was edited. `services/vcs/git.rs` is a private module of that family and does not stream stderr, so this family has its own runner.

**No `Cargo.toml` change.** Everything used (`tokio`, `serde`, `serde_json`, `time`, `sha2`, `hex`, `uuid`, `regex`, and `tempfile` for tests) was already a dependency.

## Methods and behavior

16 of 16 implemented. Every tag checks its scope first (`services::missing_scope`); `projects.mutate` decodes before the check because `requiredScopesForProjectMutation` reads the mutation.

| Method | Scope | Behavior |
| --- | --- | --- |
| `workspace.listFolders` | `filesystem:read` | The project's folders: repositories discovered inside the project folder (`discovered: true`), then the folders someone added, capped at 128. A `git` folder with no commit gets `hasCommits: false` from `rev-parse --verify --quiet HEAD^{commit}` exiting 1. An unknown or deleted project is refused with `WorkspaceFoldersError{operation: "list"}`. |
| `workspace.scanFolders` | `filesystem:read` | Sorted children, less dotted names and `node_modules`: a child that owns history is offered, and a plain child is looked into one level for repositories. A `.code-workspace` file replaces the child scan and is reported in `codeWorkspaceFile`. Submodules from `.gitmodules`, the scanned folder and its parents, duplicates by real path, and missing folders are dropped. A folder that cannot be read is refused with `Could not read <root>.` |
| `workspace.taskFolder` | `filesystem:read` | The task folder containing the path: absolute paths only, ancestors tried against both the named and the real spelling, the longest root winning. Returns `null` for a path in none, which is every path in this port (see gaps). |
| `workspace.layoutCommands` | `filesystem:read` | `worktreeLayout.create` and `.remove` from the project folder's `t3.json`, each with whether this exact text is approved. Empty for a project that declares none, or whose `t3.json` does not parse. |
| `workspace.approveLayoutCommands` | `terminal:operate` | Records the sha256 of the text that was shown (`null` withdraws it), then returns the commands as `workspace.layoutCommands` does. A file that changed since the approval is not approved. The approval is recorded even when the project is then not found, as the original's write and read are separate steps. |
| `workspace.addTaskFolderRepository` | `source-control:write` | Decodes, then refuses with `TaskFolderError{operation: "add-repository"}`: laying out a repository needs the thread's branch and worktree path. |
| `projects.createNew` | `orchestration:operate` | Folds the name to a folder name (diacritics, Windows reserved names, `-2`…`-100`), claims it under `<state_dir>/projects/` with a non-recursive `mkdir`, writes `README.md` and a generated `assets/icon.svg`, commits, then registers the project under `named-project:<uuid>`. A commit that fails is reported in `commitError` and the project still exists. |
| `projects.mutate` | `orchestration:operate` (+ `settings:write` with `scripts`) | `project.create`, `project.update` and `project.delete`, each replayed from its `commandId` receipt — including a refusal, so a retry gives the same answer. Create resolves and optionally makes the root, refuses a root another active project owns, and refuses a worktree container. Update changes only the keys it carries; `trackedFolders`, `trackFolders` and `untrackFolders` are normalized (absolute, no containment of the project folder, no duplicates by real path, ≤128). Delete marks the row deleted, which frees the folder, and forgets the project's clone. |
| `projects.createFromThread` | `orchestration:operate` | Decodes, then refuses with `OrchestrationDispatchCommandError`: it needs the thread record. |
| `threads.moveWorkspace` | `orchestration:operate` | Decodes all four `ThreadWorkspaceDestination` members, then refuses with `OrchestrationDispatchCommandError`: it needs the thread record. |
| `projectClone.start` | `source-control:write` | Prepares the destination (made when missing, refused when not empty), starts `git clone --progress`, registers the clone and the project (`project-clone-create:<id>`), and returns `{projectId, cwd, remoteUrl, repository: null}` with the remote redacted. Progress comes from Git's stderr: stage, percent and detail (≤200 characters), a stall after 20 s of silence, Git LFS progress polled every 2 s from `.git/lfs/incomplete`. On success `percent: 100` and the entry is dropped after 30 s; on failure the destination is discarded. A clone already running into the destination is refused. |
| `projectClone.cancel` | `source-control:write` | Kills the clone, discards the destination and reports `{applied}`. A clone nobody started, or one already settled, gives `applied: false`. |
| `projectClone.retry` | `source-control:write` | Discards what a failed or cancelled clone left and starts it again with the same input; `{applied: false}` for an unknown or running clone. |
| `subscribeProjectClones` | `orchestration:read` | The whole list now, then the whole list after each change, one event per change. Insertion order, as the original's `Map` has it. |
| `subscribeWorktreeSetup` | `orchestration:read` | One `null` — what the original sends for a thread it is not tracking — and the subscription stays open until the client drops it. |
| `worktreeSetup.cancel` | `orchestration:operate` | `{cancelled: false}`: no setup is tracked for any thread here. |

A payload that does not decode fails with a tagged error from the method's own union: `WorkspaceFoldersError`, `TaskFolderError`, `OrchestrationDispatchCommandError`, `ProjectMutationError` or `SourceControlRepositoryError`. For `projectClone.cancel`, `subscribeProjectClones`, `subscribeWorktreeSetup` and `worktreeSetup.cancel` the union is `EnvironmentAuthorizationError` alone, so no member fits: these return a failure whose `_tag` ends in `InvalidPayload`, which `auth/rpc/service_lane.rs` delivers as the Die defect the original's RPC layer raises before a handler runs.

### Typed refusals, recorded

| Method | Refusal | Why |
| --- | --- | --- |
| `projects.createFromThread` | `OrchestrationDispatchCommandError`: "Turning a thread's folder into a project needs the thread record, which this environment does not keep." | Needs the thread's cwd, title and worktree. |
| `threads.moveWorkspace` | `OrchestrationDispatchCommandError`: "Moving a thread to another folder needs the thread record, which this environment does not keep." | Needs the thread row and its worktree move. |
| `workspace.addTaskFolderRepository` | `TaskFolderError{operation: "add-repository"}`: "Adding a repository to a thread's task folder needs the thread's worktree, which this environment does not keep." | Needs the thread's branch and task folder. |
| `projectClone.start` with `provider` + `repository` and no `remoteUrl` | `SourceControlRepositoryError{operation: "cloneRepository", provider, detail: "The source control operation could not be completed."}` | No forge driver is registered, which is exactly what the original reports through `mapRepositoryError` when `getRepositoryCloneUrls` finds no provider. `provider: "unknown"` keeps the original's earlier "Choose a source control provider before continuing." |

## Commands and results

All from `native/rust-rewrite`, one at a time, with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` | clean |
| `cargo test --locked -p t3-native-server --test services_workspace` | 43 passed |
| `cargo test --locked -p t3-native-server` | 552 passed, 1 ignored (lib 388 + 1 ignored, `services_workspace` 43, main 20, other integration 101) |
| `WORKSPACE_WIRE_SAMPLES_OUT=server/tests/fixtures/workspace_wire_samples.json cargo test --locked -p t3-native-server --test services_workspace responses_match` | 1 passed; writes the live samples |

The workspace family's own tests: 32 unit tests in the module and 43 behavior tests in `services_workspace.rs`.

Schema decode, run from `/home/claude/t3code/packages/contracts` (Node v22.23.5, effect 4.2.0):

```
node --experimental-strip-types --no-warnings \
  /home/claude/w2-workspace/native/rust-rewrite/tools/verify-workspace-wire.mjs
```

Result: `every reply decodes, every control is refused` — 33 lines, all `ok`. The script takes each route from `WsRpcGroup.requests` in `src/rpc.ts`, builds the codec with `Schema.toCodecJson`, and decodes with `onExcessProperty: "error"` and `errors: "all"`; a stream's events use the route's element schema. It covers the 21 pinned samples (every method's success, both stream events, and six failures), 4 inline replies the samples cannot reach (a task folder that exists, a `commitError`, a stalled clone, a cancelled clone), and 8 negative controls — an unknown key on a `Project`, an undeclared clone stage, an undeclared folder state, an undeclared layout kind, a blank `projectId`, `percent: 101`, an error tag outside the method's union, and a task folder with no `anchor` — all refused, so the check is not vacuous.

## Remaining gaps

- No threads, so `projects.createFromThread`, `threads.moveWorkspace` and `workspace.addTaskFolderRepository` are typed refusals (above), `workspace.taskFolder` always answers `null`, `subscribeWorktreeSetup` always sends one `null`, and `worktreeSetup.cancel` always answers `{cancelled: false}`. `layout.rs` reads real task-folder records, so those methods come to life as soon as another family writes them.
- `project.delete` never reports `ProjectNotEmptyError`: a project here holds no threads, so `force` is accepted and changes nothing.
- The store is its own JSON file under `<state_dir>/workspace/`, not the original's SQLite project table. Receipts, rejections and the `Project` projection match; `repositoryIdentity` is always `null` and no enrichment, favicon sweep or settings-override patch runs on create, update or delete.
- `projectClone.start` resolves no forge: `provider` + `repository` without `remoteUrl` is refused, so the original's https→ssh `fallbackClone` (which only applies once a repository is resolved) is unreachable. `protocol` is decoded and then unused. `repository` in every snapshot and result is `null`.
- The original's `onCloned` work after a clone succeeds — resolving the repository identity, touching the project, refreshing Git state and enriching the project — does not run.
- `named.rs` approximates NFKD with a hand-tabulated Latin fold (Latin-1 Supplement, Latin Extended-A, and dropping U+0300–U+036F) rather than adding a Unicode normalization crate, so a name outside Latin script folds to its own characters instead of a decomposed form; the folder then falls back as the original's does.
- The clone's stall watch and LFS poll use timers rather than the original's queue pulses; a cancelled clone is killed with SIGKILL (`kill_on_drop`), where the original interrupts the fiber first.
- `redactUrlCredentials` works word by word rather than with the original's three regexes; a URL inside quotes and a query token are both removed, but a URL split across whitespace is not.
- `folders.rs` walks folders serially; the original uses a concurrency of 8. On a very large workspace the scan is slower, not different.
- `workspace.listFolders` and `workspace.layoutCommands` read the project from this family's store, so they see only projects this family created.
