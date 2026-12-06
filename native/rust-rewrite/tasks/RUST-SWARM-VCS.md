# RUST-SWARM-VCS: the source-control RPC family

- **ID:** RUST-SWARM-VCS
- **State:** done, ready for integration (not pushed, no PR)
- **Branch:** `swarm/vcs`
- **Base:** `e3ecbca9` (`e3ecbca9a2d7d110328b6c232e448da3148bde4f`)

## Changed files

| File | What |
| --- | --- |
| `server/src/services/vcs.rs` | Replaces the placeholder: route table (scope, operation, error union), payload decoding field for field, cwd bounds, dispatch. |
| `server/src/services/vcs/git.rs` | Git runner: `tokio::process`, no shell, argv only, 30 s default deadline, 1,000,000-byte output cap (or truncate), at most 8 processes, repository-selector env removed, `GIT_OPTIONAL_LOCKS=0`, `LANGUAGE=C`, no prompts. `GitCommandError` with the original's reason classifier and detail sentences. |
| `server/src/services/vcs/repo.rs` | `vcs.init`, `vcs.listRefs`, `vcs.createRef`, `vcs.switchRef`, `vcs.createWorktree`, `vcs.removeWorktree`, `vcs.pull`. |
| `server/src/services/vcs/status.rs` | Local and remote status, branch status, refs digest, the files the streams watch. |
| `server/src/services/vcs/watch.rs` | `subscribeVcsStatus` and `subscribeVcsBranch`, plus the process-wide change signal. |
| `server/src/services/vcs/review.rs` | `review.getBranchCommits`, `review.getDiffPreview`, `review.getDiffFileContents`. |
| `server/tests/services_vcs.rs` | 19 behavior tests, temp dirs only. |
| `server/tests/fixtures/vcs_wire_samples.json` | The 22 samples the Node decode accepted, pinned. |

Read-only reuse: `git_status.rs` (porcelain v2 parser and local status projection) and `git_refs.rs` (ref paging). No existing module was edited. No numstat parser was added (RUST-GIT-02 owns it). No new dependency.

## Methods and behavior

| Method | Scope | Behavior |
| --- | --- | --- |
| `vcs.init` | `source-control:write` | `git -C <cwd> init`, 10 s, 64 KB. Errors are `VcsError` members: `VcsProcessExitError` (with `failureKind`), timeout, output limit, spawn, missing exit code; `kind: jj` → `VcsUnsupportedOperationError` "No jj VCS driver is registered."; `kind: unknown` → `VcsUnsupportedOperationError` from `resolveRequestedKind`. Returns `null`. |
| `vcs.listRefs` | `orchestration:read` | One `for-each-ref` snapshot (16 MB cap) plus remotes, worktree list and current branch; recency then name; paged by `git_refs::list_refs_page`. A non-repository returns `isRepo: false`. `upstreamRef` stays `refs/remotes/...`, as the original prints `%(upstream)`. |
| `vcs.createRef` | `source-control:write` | `git branch -- <name>` (10 s, fallback "git branch create failed"), then an optional switch. |
| `vcs.switchRef` | `source-control:write` | The original's local / tracking / new-tracking choice, `checkout ... --` with no deadline and the original's checkout failure sentences; returns `branch --show-current`. |
| `vcs.createWorktree` | `source-control:write` | `path` must be `null`. Folder: `<state_dir>/worktrees/<repo>/<branch, / → -, ≤ 23 bytes>-<sha256(commonDir \0 branch)[..16]>`, `-2`, `-3` when taken. New branch with `--no-track` (tracking a remote start point), `worktree add`, and on failure `branch -D` of the branch it made. With `baseRefName`, writes `branch.<new>.t3-merge-base` (and `t3-merge-base-ref` for a remote base). |
| `vcs.removeWorktree` | `source-control:write` | `worktree remove [--force] -- <path>`, 300 s; a worktree Git already forgot is pruned and counts as removed. The path is bounded like `cwd`. Returns `null`. |
| `vcs.pull` | `source-control:write` | Detached HEAD and missing upstream refused with the original sentences; `pull --ff-only`, no deadline; `pulled` or `skipped_up_to_date` by comparing HEAD before and after; `upstreamRef` like `origin/main`. |
| `vcs.refreshStatus` | `orchestration:read` | Local status (porcelain v2) + remote status (upstream ahead/behind, ahead of default base) + `refsDigest`; wakes open streams. |
| `vcs.refreshBranch` | `orchestration:read` | Wakes open streams; returns `null`. |
| `subscribeVcsStatus` | `orchestration:read` | Initial `{_tag: snapshot, local, remote}` (`remote: null` with `includeRemote: false`), then `localUpdated` / `remoteUpdated` only when a value changes. |
| `subscribeVcsBranch` | `orchestration:read` | Initial `{refName, isRepo}`, then each change. |
| `review.getBranchCommits` | `filesystem:read` | Merge base by explicit base, configured base, default branch, `main`, `master`; `log -z` up to 101 records, 128 KB; 100 commits and `truncated`; subjects cut at 300 UTF-16 units. |
| `review.getDiffPreview` | `filesystem:read` | Working-tree and branch-range sources (or one, by `sourceKind`), or a commit source by `commitSha`. Untracked files appear as new files through a temporary index under `<state_dir>/tmp`, removed after the call. Patch cap 120,000 bytes (1 MB for one file); `diffHash` = sha256 of `JSON.stringify([diff, []])`. |
| `review.getDiffFileContents` | `filesystem:read` | `show <rev>:<path>` (1 MB) for the old side; the working tree for the new side, kept inside the repository root by real path; binary files refused. Commit sources check the parent still matches. |

Every tag checks its scope first (`services::missing_scope`). A payload that does not decode fails with a tagged error from the method's own union: `GitCommandError` (refs, worktrees, pull), `GitManagerError` (status and streams), `VcsRepositoryDetectionError` (init and review). A cwd outside the workspace root and `<state_dir>/worktrees`, after `..` and symlinks resolve, is refused; review methods use the original sentence "Review <subject> cwd must stay within the configured workspace root."

## Commands and results

All from `native/rust-rewrite`, run one at a time.

| Command | Result |
| --- | --- |
| `cargo test --locked -p t3-native-server` before the change | 322 passed, 1 ignored (baseline from the brief) |
| `cargo fmt --all` | clean |
| `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` | clean |
| `cargo test --locked -p t3-native-server` | 350 passed, 1 ignored (lib 293 + 1 ignored, main 20, services_vcs 19, other integration 18) |
| `VCS_WIRE_SAMPLES_OUT=/tmp/vcs-schema/samples-final.json cargo test --locked -p t3-native-server --test services_vcs responses_match` | 1 passed; writes the live samples |

Schema decode, from `/home/claude/t3code/packages/contracts` (Node v22.23.5, effect 4.2.0):

```
node --experimental-strip-types --no-warnings /tmp/vcs-schema/decode.mjs /tmp/vcs-schema/samples-final.json
node --experimental-strip-types --no-warnings /tmp/vcs-schema/decode.mjs server/tests/fixtures/vcs_wire_samples.json   (absolute path)
```

Result for both: `ALL 22 SAMPLES DECODE`, codec `Schema.toCodecJson`, decoded with `onExcessProperty: "error"`. The script takes each route from `WsRpcGroup.requests` in `src/rpc.ts` and decodes successes with the route's success schema (a stream's element schema for the two streams) and failures with its error schema. Samples: every method's success (`vcs.init`, `vcs.removeWorktree` and `vcs.refreshBranch` as `null` → void), a commit preview, the status stream's `snapshot`, `localUpdated` and `remoteUpdated` events, and five failures (`GitCommandError` with `reason`, `GitManagerError`, `VcsRepositoryDetectionError`, `VcsUnsupportedOperationError`, `EnvironmentAuthorizationError`). Four negative controls (a missing `truncated`, an unknown pull status, a string count, a blank worktree path) are refused, so the check is not vacuous. `responses_match_the_pinned_wire_samples` compares the live responses' JSON shape with the pinned file.

## Remaining gaps

- Per-file `insertions` / `deletions` in `workingTree` are 0, and review sources omit `files`, until the numstat reader of RUST-GIT-02 lands.
- `pr` is always `null` (no forge); `sourceControlProvider`, `branchChanges` and `refsRevision` are omitted (all optional).
- No automatic upstream fetch: remote counts come from local tracking refs, so `localOnly` and `listRefs.refresh` are accepted and change nothing.
- Streams poll HEAD and the index every 500 ms and wake on a process-wide signal that every mutation and refresh raises, instead of a file watch; remote status is re-read every 15 s.
- A deadline kills Git with SIGKILL (`kill_on_drop`); the original sends SIGTERM first. Output is lossy UTF-8 (no GB18030 fallback). Stderr past the cap is cut silently.
- Not ported: task-folder worktree paths, sparse checkout, checkout cache, submodule update, the checkout lease, ref-lock and config-lock retries, the `$Id$` ident collapse, the server-internal path check.
- Review: `trackedOnly`, `metadataOnly` and `completionToken` are accepted, but the result is always complete (no `incomplete`); change types are not computed.
- The cwd bound is stricter than the original for `vcs.*` (which accepts any folder) and consults no known-workspaces registry; `<state_dir>/worktrees` stands in for it.
- Ties in ref order compare bytes, not `localeCompare`. `vcs.init` spawns from the workspace root, not the server's own cwd.
