# RUST-SWARM-FORGE: the forge RPC family (source control, issue trackers, issues)

- **ID:** RUST-SWARM-FORGE
- **State:** done, ready for integration (not pushed, no PR)
- **Branch:** `swarm2/forge`
- **Base:** `583dc417` (`583dc4172a85e4af4ef29675cc41fcb7cfc6079a` — `feat(native): serve the service families over the RPC socket`)
- **Methods:** 24 of 24 answered; 2 of them answer a typed refusal by design (see Gaps)
- **Cargo.toml:** unchanged. No new dependency; `base64` and `uuid` were already there.

## Changed files

| File | What |
| --- | --- |
| `server/src/services/mod.rs` | The two allowed lines: `pub mod source_control;` and the route-chain arm before `settings`. |
| `server/src/services/source_control.rs` | Route table (tag → scope → submodule), payload decoding helpers (`Payload`, bounds, literals, lists, records), `invalid_payload`. |
| `server/src/services/source_control/transport.rs` | `Tool::run` (argv only, no shell, deadline, output cap, `Stdio::null()` stdin when there is no body), `gh api` requests, plain HTTP through `curl`, one `parse_http` for `-i` output, `first_safe_line` so a diagnostic never carries a credential. |
| `server/src/services/source_control/hosts.rs` | Host settings read from the settings family's `settings.json` (read-only), the app-host list and feature flag, the device-flow session store at `state_dir/source_control/github-sign-ins.json` (0600), `write_private`. |
| `server/src/services/source_control/remotes.rs` | Git remotes → host/scope bindings, the remote URL parser (ssh, https, scp-like), credential redaction. |
| `server/src/services/source_control/github.rs` | `gh auth status --json hosts` parsing, `effectiveGitHubAccount`, the viewer read, the answer classifier (`Outcome`) and its detail sentences, app-token requests. |
| `server/src/services/source_control/discovery.rs` | `server.discoverSourceControl`: the two VCS drivers and all nine providers, version probes, auth projection. |
| `server/src/services/source_control/repository.rs` | `lookupRepository`, `cloneRepository`, `publishRepository`, `appAccess`, `starred`, `star`. |
| `server/src/services/source_control/signin.rs` | `signInStart` / `signInWait` / `signInCancel`: the GitHub device flow, one pending sign-in per host, the original's refusal sentences. |
| `server/src/services/source_control/trackers.rs` | `issueTrackers.list` / `connect` / `bindProject`: the Linear and Jira descriptors, probes, and the store at `state_dir/source_control/issue-trackers.json` (0600). |
| `server/src/services/source_control/issue_json.rs` | Pure mapping of GitHub's GraphQL answers to the issue contracts (`gitHubIssueJson.ts`): states, reactions, comments, events, linked pull requests, permissions. |
| `server/src/services/source_control/issues.rs` | The eleven `issues.*` methods, the GraphQL documents, the search query builder, the REST writes. |
| `server/tests/services_source_control.rs` | 43 behavior tests; stub `gh` and `curl` on PATH, local bare repositories, temp dirs only. |
| `server/fixtures/source_control-*.json` | 17 pinned wire files: 15 replies, the 24 request payloads, 5 typed refusals. |
| `tools/verify-source-control.mjs` | Decodes every pinned file with the original's own Effect schema, taken from `WsRpcGroup.requests`. |

No existing module was edited apart from the two lines in `services/mod.rs`. Nothing is shared with the pull-request worker: the reaction fragment and the add/remove mutations are this module's own document strings.

## Methods and behavior

| Method | Scope | Behavior |
| --- | --- | --- |
| `server.discoverSourceControl` | `orchestration:read` | Git and jj probed by `--version` (jj reported `implemented: false`); all nine providers listed with label, install hint and auth. GitHub resolves the credential the original's way — a token saved in Settings, then the app sign-in, then `GH_TOKEN`/`GITHUB_TOKEN`, then the `gh` login — and proves it with a `user` read before reporting `authenticated`. |
| `sourceControl.lookupRepository` | `orchestration:read` | `repos/{owner}/{repo}` on the host from the selector, the repo's remotes or the chosen account. A selector may be `owner/name`, a URL or an ssh address. Not found names the repository; every other failure is the one sentence "The source control operation could not be completed." |
| `sourceControl.cloneRepository` | `source-control:write` | Destination resolved with `~` expansion, `..` popped and no symlink; refused when it exists and is not empty. 120 s budget, `GIT_PROGRESS_DELAY=0`, ssh→https and https→ssh fallback on an authentication or host-key failure. The URL in a diagnostic is redacted. |
| `sourceControl.publishRepository` | `source-control:write` | Creates the repository (`user/repos` or `orgs/{org}/repos`), adds or reuses the remote, pushes the current branch; a checkout with no commits answers `remote_added`, otherwise `pushed`. |
| `sourceControl.signInStart` | `settings:write` | `login/device/code` on the app host; answers the user code, the verification URI and the deadline, and starts one poller per host. Without the app client id, or for another provider or host, it refuses `unsupported` with the original's wording. |
| `sourceControl.signInWait` | `settings:write` | Waits on the poller: `access_token` is saved 0600 and the account read back; `expired_token`, `access_denied`, a replaced sign-in and a cancel each answer their own reason. Nothing in progress is `not-started`. |
| `sourceControl.signInCancel` | `settings:write` | Ends the pending sign-in, aborts its poller, writes nothing. |
| `sourceControl.appAccess` | `orchestration:read` | `covered`, `not-covered` or `signed-out`, from the app sign-in's installations (100 per page, 10 pages). A host GitHub cannot answer for counts as covered, as the original does. |
| `sourceControl.starred` | `orchestration:read` | `user/starred/{owner}/{repo}`: 204 is starred, 404 is not, a name that is not `owner/repo` is not. |
| `sourceControl.star` | `source-control:write` | `PUT user/starred/{owner}/{repo}`. |
| `issueTrackers.list` | `orchestration:read` | The Linear and Jira descriptors with their credential labels and fields, the saved accounts, and the project bindings. |
| `issueTrackers.connect` | `settings:write` | Checks the key before it is stored — Linear `T3Viewer` (`authorization: <token>`, no Bearer), Jira `myself` + paged `project/search` over basic auth on an https `*.atlassian.net` origin — then saves it 0600. A null token disconnects and drops that account's bindings. A key the tracker rejects is `rejected`, a tracker that could not be reached is `failed`, and neither stores anything. |
| `issueTrackers.bindProject` | `settings:write` | Binds a project to a tracker scope and its additional scopes; an account the server never saved is refused; an unbind that names another account leaves the binding alone. |
| `issues.list` | `orchestration:read` | One GraphQL search per git host scope, built like the original (`is:issue repo:…`, state, involvement, labels, assignees, sort, terms); per-scope cursors, per-project errors, the tracker rows and the scope list. A bound standalone tracker is listed as unreadable rather than left out. |
| `issues.detail` | `orchestration:read` | The issue, its body, labels, assignees, the four fixed states, viewer permissions, the last page of comments with its backwards cursor, the timeline events, linked pull requests and the reaction groups (the viewer stays in `count`, never in `actors`). `writable` is false for a repository outside the project. |
| `issues.comments` | `orchestration:read` | One older page before the cursor the detail handed over. |
| `issues.templates` | `orchestration:read` | The GraphQL `issueTemplates`, plus `blankIssuesEnabled` read from `.github/ISSUE_TEMPLATE/config.yml` without a YAML parser. |
| `issues.candidates` | `orchestration:read` | Labels and assignable users, with `truncated` when either has another page; an issue-type or state picker is empty, because GitHub has neither. |
| `issues.create` | `source-control:write` | `POST repos/{scope}/issues`; answers the key, the display key and the URL. |
| `issues.comment` | `source-control:write` | Verifies the issue exists, then `POST …/issues/{n}/comments`. |
| `issues.update` | `source-control:write` | `PATCH …/issues/{n}`; a label or assignee GitHub silently dropped is reported, because changing them needs triage access. |
| `issues.setState` | `source-control:write` | Only the four states GitHub has; reopening and closing use `state` and `state_reason`. Changing why a closed issue closed is refused with the original's sentence. |
| `issues.react` | `source-control:write` | Add/remove on the issue, or on a comment after proving the comment belongs to that issue. |
| `issues.linkedThreads` | `orchestration:read` | Decodes a `ThreadIssueKey` (tracker-level, no project) and answers `IssueUnavailableError{reason: "tracker-unsupported"}`: the links live in the orchestration database, which this family does not own. |

Every tag checks its scope first (`services::missing_scope`), and a payload that does not decode fails with `RpcInvalidPayload` naming the field. No test touches the network: `gh` and `curl` are stub scripts on PATH, remotes are local bare repositories, and git runs with `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1`. No credential is ever written to a diagnostic, a fixture or a log line.

## Commands and results

All from `native/rust-rewrite`, one at a time, with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` | clean |
| `cargo test --locked -p t3-native-server` | 565 passed, 1 ignored, 0 failed (401 lib, 20 main, 43 `services_source_control`, 101 other integration) |
| `cargo test --locked -p t3-native-server source_control` | 45 unit tests passed (the module's own) |
| `UPDATE_SOURCE_CONTROL_FIXTURES=1 cargo test … --test services_source_control pinned_` | rewrites the pinned wire files from the live replies |

Wire contract, from `/home/claude/t3code/packages/contracts` (Node v22.23.5, effect 4.2.0):

```
node --experimental-strip-types --no-warnings \
  /home/claude/w2-forge/native/rust-rewrite/tools/verify-source-control.mjs
```

Result: 44 lines of `Original TypeScript codec matched …` — 15 replies against their tag's `successSchema`, all 24 payloads against their tag's `payloadSchema`, and 5 refusals (`SourceControlRepositoryError`, `SourceControlSignInError`, `IssueUnavailableError`, `IssueOperationError`, `IssueTrackerConnectionError`) against their tag's `errorSchema`. The codec is `Schema.toCodecJson`, which is the canonical JSON form the RPC puts on the wire, so an `Option` reads as `{"_tag":"Some"}` exactly as the server sends it; the check is a decode followed by an encode compared with the file, so a field the contract does not know fails as loudly as a missing or mistyped one. The script needs `packages/contracts/node_modules` reachable from the worktree (a symlink to the main checkout's, removed afterwards). This check caught one real bug: `issues.linkedThreads` was requiring a `projectId` its payload (`ThreadIssueKey`) does not have.

## Divergences from the original

- **Where credentials live.** `settings.json` belongs to the settings family, so this family only reads it. Device-flow sessions go to `state_dir/source_control/github-sign-ins.json` and tracker credentials and bindings to `state_dir/source_control/issue-trackers.json`, both 0600. The original keeps both in its settings store.
- **Transport.** No HTTP client dependency: GitHub goes through `gh api --include` (the original's own credential path) and everything else through `curl --include`, both argv-only, deadlined and output-capped, so a test can stub either on PATH.
- **One project.** The original resolves projects through `ProjectService` and the orchestration SQLite database. Opening it here would migrate another family's schema, so the lane is modelled as one project: the id the client names, titled by the workspace folder, with its scopes read from the checkout's git remotes.

## Remaining gaps

- **Linear and Jira issues are not read.** They are connected and bound here, but `issues.*` answers `IssueUnavailableError{reason: "tracker-unsupported", tracker}` for them; porting their two mappers is about two thousand more lines. GitHub is the only issue driver.
- **`issues.linkedThreads`** answers the same refusal (with no `tracker`), because thread links live in the orchestration database.
- **GitHub's issue-statuses preview** (`IssueDetailWithStatus`, `IssueStatuses`, `SetIssueStatus`) is not ported: every repository offers the four fixed states Open, Completed, Not planned, Duplicate.
- **YAML issue forms** are not parsed, so only the GraphQL `issueTemplates` are returned; `config.yml` is read for `blank_issues_enabled` alone.
- **The other eight forges** are probed for a version only; their auth reads `unknown` and their repository and issue methods refuse. Only GitHub has a driver.
- `issues.list` reads at most one page per scope per call and sorts the merged rows by the chosen field; the original interleaves pages across trackers.
- No fetch before a read: `issues.list` counts and cursors come from the search answer alone.
- The sign-in poller lives in process memory, so a restart loses a pending sign-in and `signInWait` answers `not-started`.
- `appAccess` reads installations fresh on every call (no cache), and stops after ten pages.
