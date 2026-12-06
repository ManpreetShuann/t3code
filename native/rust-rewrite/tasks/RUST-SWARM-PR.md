# RUST-SWARM-PR: the `pull_requests` family

Slice PR of the Rust port: the 38 change-request methods of `WsRpcGroup`, as
`server/src/services/pull_requests{,/*}.rs`. GitHub is the only driver, reached the way the
original reaches it, through the `gh` CLI. Branch `swarm2/pr`, base `583dc417`.

## What the port reads from

- `apps/server/src/pullRequest/PullRequestService.ts` — the service, its refresh epochs, the
  reported-state memory and the `subscribeRefreshes` streams.
- `apps/server/src/sourceControl/threadPullRequests.ts` — the linked-thread reads.
- `packages/source-control-core` — the provider interface, the typed errors and the rollup rules.
- `packages/source-control-github` — `GitHubPullRequestApi.ts`,
  `GitHubSourceControlProvider.ts`, `gitHubPullRequestJson.ts`, `GitHubCredentials.ts`,
  `pullRequestReads.graphql`, `sourceControlProvider.graphql`.
- `apps/server/src/git/GitManager.ts` — `resolvePullRequest`, `preparePullRequestThread`,
  `runStackedAction`, `summarizeGitActionResult` and the toast builders.
- `packages/contracts/src/{pullRequest,pullRequestReviewGuide,git,rpc,clientRpcPermissions}.ts`
  and `apps/server/src/auth/RpcAuthorization.ts` — every payload, reply and scope.

## Methods

All 38 are dispatched, decode their payload strictly and answer the original's shape. 33 do the
original's work against GitHub; 5 answer a typed refusal, listed under Gaps.

| Method | Scope | State |
| --- | --- | --- |
| `pullRequests.list` | `orchestration:read` | done |
| `pullRequests.listStats` | `orchestration:read` | done |
| `pullRequests.filterOptions` | `orchestration:read` | done |
| `pullRequests.summary` | `orchestration:read` | done |
| `pullRequests.routing` | `orchestration:read` | done |
| `pullRequests.routingIdentity` | `orchestration:read` | done |
| `pullRequests.stack` | `orchestration:read` | done |
| `pullRequests.linkedThreads` | `orchestration:read` | refusal (no orchestration engine) |
| `pullRequests.detail` | `orchestration:read` | done |
| `pullRequests.preview` | `orchestration:read` | done |
| `pullRequests.checks` | `orchestration:read` | done |
| `pullRequests.activity` | `orchestration:read` | done |
| `pullRequests.reviewGuide` | `orchestration:read` | empty guide (no model) |
| `pullRequests.generateReviewGuide` | `orchestration:operate` | refusal (no model) |
| `pullRequests.threadComments` | `orchestration:read` | done |
| `pullRequests.diffFileContents` | `orchestration:read` | done |
| `pullRequests.filesViewed` | `orchestration:read` | done |
| `pullRequests.changeBreakdown` | `orchestration:read` | done |
| `pullRequests.setFilesViewed` | `source-control:write` | done |
| `pullRequests.runAction` | `source-control:write` | done (stack scope refused) |
| `pullRequests.update` | `source-control:write` | done |
| `pullRequests.comment` | `source-control:write` | done |
| `pullRequests.updateComment` | `source-control:write` | done |
| `pullRequests.submitReview` | `source-control:write` | done |
| `pullRequests.replyToThread` | `source-control:write` | done |
| `pullRequests.setThreadResolution` | `source-control:write` | done |
| `pullRequests.setReaction` | `source-control:write` | done |
| `pullRequests.invalidate` | `orchestration:read` | done |
| `pullRequests.reportState` | `orchestration:read` | done |
| `pullRequests.subscribeRefreshes` | `orchestration:read` | done (stream) |
| `pullRequests.subscribeLinkedThreadRefreshes` | `orchestration:read` | done (stream) |
| `pullRequests.reviewerCandidates` | `orchestration:read` | done |
| `pullRequests.requestReviewers` | `source-control:write` | done |
| `pullRequests.labelCandidates` | `orchestration:read` | done |
| `pullRequests.setLabels` | `source-control:write` | done |
| `git.resolvePullRequest` | `orchestration:read` | done |
| `git.preparePullRequestThread` | `source-control:write` | local mode only |
| `git.runStackedAction` | `source-control:write` | commit/push only (stream) |

## How GitHub is reached

The crate has no HTTP client and this slice adds no dependency, so every REST and GraphQL call
goes through the CLI the original already drives:

- `gh auth token --hostname <host>` for the credential, after the environment token
  (`GH_TOKEN`/`GITHUB_TOKEN` for github.com and `*.ghe.com`, the enterprise variables only when
  `GH_HOST` names the host), cached for five minutes as `GitHubCredentials` does, and dropped on
  a 401 so the next read asks again.
- `gh api --hostname <host> graphql --input -` with `{query, variables}` on stdin.
- `gh api --hostname <host> -X <METHOD> [--input -] <path>` for the REST calls the original makes
  (review submission, reviewer requests, labels, workflow approvals, file lists, blobs).

Four calls run at once, as the original's concurrency bound does. GraphQL errors are classified
the original's way: `NOT_FOUND` alone on a lookup path is a not-found, anything else a response
error, and a 401 is unauthenticated.

## Deviations from the original, recorded

1. **The project register.** The original reads projects from the orchestration project store.
   That store belongs to a family this port has not reached and `COMMON.md` forbids sharing state
   between families, so this family keeps its own register at
   `<state_dir>/pull_requests/projects.json`: `{ "projects": [{ "id", "title", "root",
   "remoteUrl"?, "provider"? }] }`. Identity comes from `remoteUrl`, or from
   `git -C <root> config --get remote.origin.url`. An unknown project gets the original's typed
   errors (`provider-unsupported`, `repository-without-project`, `resolveRepository`).
2. **List cursors.** The original encodes `{updatedBefore, seenAt}` into its cursor. This port
   passes GitHub's own `endCursor`, still keyed by `listCursorKey(host, repository)` and still
   opaque to the client, so the page-forward behaviour matches but the cursor's bytes do not.
3. **`allowStale`.** Decoded strictly for parity and then unused, because this port holds no read
   cache for it to relax.
4. **No read cache and no background refresh.** Every read goes to the host. The refresh epochs
   and the reported-state memory are kept, so a write still wakes every subscriber.

## Gaps (typed refusals)

Each answers the original's own error type, so the client renders a refusal rather than a hang.

- `pullRequests.generateReviewGuide` — needs the source-control writer model; answers
  `PullRequestOperationError{operation: "reviewGuide"}`. `pullRequests.reviewGuide` answers
  `{guide: null, run: null, currentHeadSha}`, which is what the original answers before a guide
  has been generated.
- `pullRequests.linkedThreads` — needs the orchestration engine's thread store; answers
  `{threads: []}`.
- `pullRequests.runAction` with a `stackNumber` and any action but `disable-auto-merge` — the
  original walks the stack through the engine; refused rather than applied to one layer.
- `git.preparePullRequestThread` with `mode: "worktree"`, and any cross-repository (fork) head in
  local mode — both need writes to the repository's worktrees or remotes that this port does not
  make.
- `git.runStackedAction` with `featureBranch`, `create_pr` or `commit_push_pr`, and a commit with
  no message — all need the writer model that names a branch, a commit or a change request.
- Every host but GitHub (GitLab, Bitbucket, Azure DevOps, Forgejo, anything unrecognised) —
  `PullRequestUnavailableError{reason: "provider-unsupported"}` from `projects::require`, and in
  `pullRequests.list` an unconfigured provider row rather than a failed read.

## Tests

- 65 unit tests in the module, on decoding, the host-name and remote parsers, the search query,
  the check rollup, the refresh epochs and the Git runner's parsers.
- 72 integration tests in `server/tests/services_pull_requests.rs`. GitHub is faked by a stub
  `gh` on PATH that answers from files the test writes and logs every call, so a write is checked
  by what it sent. Each test gets its own `*.ghe.com` host, so the credential cache cannot bleed
  between them. Git tests run against a local bare repository with `GIT_CONFIG_GLOBAL=/dev/null`
  and `GIT_CONFIG_NOSYSTEM=1`. No network, no real credential.
- 25 pinned replies in `server/fixtures/pull_requests-{reads,git,errors}.json`, each naming the
  original schema it must decode with. The same tests rebuild and compare them, so a change in
  the port shows up there; `T3_WRITE_FIXTURES=1` rewrites them after a deliberate change.
- `node tools/verify-pull_requests.mjs` decodes all 25 with the original Effect schemas, read
  straight from `packages/contracts/src/*.ts`. Pass `--contracts <path>` for a checkout whose
  dependencies are installed.

## Checks

From `native/rust-rewrite`, with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`:

- `cargo fmt --all --check` — clean.
- `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` — clean.
- `cargo test --locked -p t3-native-server` — 421 lib, 20 bin and 174 integration tests pass.
- `node tools/verify-pull_requests.mjs` — 25 of 25 pinned replies decode.

No `Cargo.toml` or `Cargo.lock` change. `server/src/services/mod.rs` gained only the `pub mod`
line and the one dispatch call, before the scheduled family's.
