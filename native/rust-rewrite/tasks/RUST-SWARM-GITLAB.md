# RUST-SWARM-GITLAB: the GitLab driver of the change-request and forge families

- **ID:** RUST-SWARM-GITLAB
- **State:** done, ready for integration (not pushed, no PR)
- **Branch:** `swarm3/gitlab`
- **Base:** `86a945cb` (`feat(native): route the wave 2 service families`)
- **Methods:** 31 of 31 provider-served `pullRequests.*` tags answered, and 13 of 13 forge tags a
  GitLab project reaches (3 repository operations, the sign-in state in discovery, 9 `issues.*`);
  `issues.list` and `issues.linkedThreads` answer a typed refusal by design (see Gaps).
- **Cargo.toml:** unchanged. No new dependency: everything runs through the forge family's own
  process transport.

Ported from `packages/source-control-gitlab` (`GitLabCli.ts`, `GitLabPullRequestCli.ts`,
`GitLabPullRequestProvider.ts`, `gitLabMergeRequestJson.ts`, `gitLabMergeRequests.ts`,
`GitLabSourceControlProvider.ts`, `gitLabAuthStatus.ts`, `GitLabIssueTracker.ts`,
`gitLabIssueJson.ts`), with the original's transport kept exactly: every call is `glab`, never a
direct HTTP request.

## New files

| File | What |
| --- | --- |
| `server/src/services/source_control/gitlab_api.rs` | The transport: `glab api <path>`, `--include` paging (`get_paged`, `split_paged`), `--method`/`--input -` writes, `glab api graphql` with `{query,variables}` on stdin, `glab mr <sub>`, `glab auth status`. `GITLAB_HOST` is set per call and the environment's token is blanked for any host but `default_host()`, so one host's login never reaches another. `classify` maps stderr to `Missing`/`Unauthenticated`/`RateLimited`/`NotFound`/`Failed`, and `Failure::optional` is the original's `isOptionalReadFailure`. |
| `server/src/services/source_control/gitlab.rs` | `GitLabSourceControlProvider`: the repository read (`projects/<path>` → `path_with_namespace`, `web_url`, `ssh_url_to_repo`), `createRepository` (namespace looked up by path, then `POST projects`), the selector parser (`owner/name`, a URL, an ssh address, a merge-request page), and `cli_auth` over `parse_auth_status` (`glab auth status` prints its host lines on stderr, as `gh` does). |
| `server/src/services/source_control/gitlab_shared.rs` | What both families share: the eight award-emoji names ↔ contract reactions, the reaction groups, and the actor mapping. |
| `server/src/services/source_control/gitlab_issue_json.rs` | `gitLabIssueJson.ts`: issue summaries, states, labels, assignees, notes, label and state events, linked merge requests, templates, candidates, permissions. |
| `server/src/services/source_control/gitlab_issues.rs` | `GitLabIssueTracker`: the nine `issues.*` methods a GitLab tracker serves, their REST paths, note paging, award paging and the typed refusal for the two it does not. |
| `server/src/services/pull_requests/gitlab.rs` | The driver's seam: `serves`, `one`, `list`/`Listing`, `list_stat`, `filter_options`, `routing_identity`, the tag match for all 31 methods, and the `PullRequestUnavailableError`/`gitLabProviderFailure` wording. |
| `server/src/services/pull_requests/gitlab_json.rs` | `gitLabMergeRequestJson.ts`: list entries, summaries, previews, details, capabilities (`updateMethods: ["rebase"]`, `referenceSigils: ["#","!"]`, `viewedFiles: "environment"`, `withheldFileDiff`), checks, comments, review threads and their positions, commits, reactions, the GraphQL documents and their readers (`approvedBy` list states, diff stats, file stats, label permission, source branch, maintainer edits). |
| `server/src/services/pull_requests/gitlab_reads.rs` | The 18 reads, each composed as the original composes it: REST detail plus the GraphQL extras, pipeline or stage checks, merge capabilities from `projects/<p>`, `diverged_commits_count` for `baseComparison`, the activity read that pages notes, discussions, commits and awards in one pass. |
| `server/src/services/pull_requests/gitlab_writes.rs` | The 11 writes: `glab mr merge/update/close/reopen/rebase` with the original's flags, `disable-auto-merge` through `cancel_merge_when_pipeline_succeeds`, the branch delete and the revert (new branch, revert commit, new merge request, cleanup on failure), notes, discussions, approvals, award emoji, reviewer ids and labels (an unknown label is refused rather than created). |
| `server/tests/services_gitlab.rs` | 45 behaviour tests against a stub `glab` on PATH, plus the pinned-fixture test. No network, no credential. |
| `server/fixtures/gitlab-*.json` | 18 pinned wire files: 16 replies and 3 typed refusals. |
| `tools/verify-gitlab.mjs` | Round-trips every pinned file through `WsRpcGroup`'s own success or error schema from `packages/contracts`, so a shape that drifts from the TypeScript contract fails there too. |

## Hook edits, verbatim

Nine places, each a `mod` declaration or one guard that chooses a driver by provider. Nothing else
in an existing module changed.

`server/src/services/pull_requests.rs`

```rust
// Driver choice by provider: the GitLab driver of this family.
mod gitlab;
```

```rust
// Driver choice by provider: a host whose projects are a forge's own answer for it.
if gitlab::serves(state_dir, &host) {
    return gitlab::routing_identity(&host).await.into();
}
```

```rust
// Driver choice by provider: a project on a forge with its own driver is served by
// it, and `None` means this reference is not one of its projects.
if let Some(answered) = gitlab::one(refreshes, state_dir, tag, fields, &reference).await {
    return answered.into();
}
```

`server/src/services/pull_requests/projects.rs` — `with_a_driver`'s one condition:

```rust
if matches!(
    target.project.provider.as_str(),
    "github" | super::gitlab::KIND
) {
```

`server/src/services/pull_requests/reads.rs` — `use super::gitlab;`, then in `list`:

```rust
// Driver choice by provider: a host whose projects are all one forge's is read by its driver.
let driven = gitlab::list(&scoped, input).await;
```

```rust
if driven.claims(host) {
    continue;
}
```

```rust
driven.merge(
    &mut viewers,
    &mut providers,
    &mut entries,
    &mut errors,
    &mut next_cursors,
    &mut truncated,
);
```

in `list_stats`:

```rust
if target.project.provider == gitlab::KIND {
    // Driver choice by provider: that forge's own driver reads its counts.
    if let Some(stat) = gitlab::list_stat(&target).await {
        stats.push(stat);
    }
    continue;
}
```

and in `filter_options`:

```rust
// Driver choice by provider: with no GitHub project in scope, a forge with its own driver
// answers for its own.
if !scoped.iter().any(|one| one.provider == "github")
    && let Some(project) = scoped.iter().find(|one| one.provider == gitlab::KIND)
{
    return gitlab::filter_options(project, input).await;
}
```

`server/src/services/source_control.rs`

```rust
// Driver choice by provider: the GitLab driver of this family, and of `pull_requests`.
#[path = "source_control/gitlab.rs"]
pub mod gitlab;
```

`server/src/services/source_control/repository.rs` — `use super::gitlab;`, one predicate the three
provider guards now call, and one arm in each of `read_repository` and `create_repository`:

```rust
/// Driver choice by provider: the forges this family has a repository driver for. Every other
/// provider is answered as unavailable, as the original's unimplemented drivers are.
fn driven(provider: &str) -> bool {
    matches!(provider, GITHUB | gitlab::KIND)
}
```

```rust
if provider == gitlab::KIND {
    return match gitlab::clone_urls(operation, selector).await {
        Ok((name_with_owner, url, ssh_url)) => Ok(CloneUrls {
            name_with_owner,
            url,
            ssh_url,
        }),
        Err(error) => Err(Dispatch::Failure(error)),
    };
}
```

```rust
if input.provider == gitlab::KIND {
    return match gitlab::create_repository(&input.repository, input.visibility).await {
        Ok((name_with_owner, url, ssh_url)) => Ok(CloneUrls {
            name_with_owner,
            url,
            ssh_url,
        }),
        Err(error) => Err(Dispatch::Failure(error)),
    };
}
```

`server/src/services/source_control/issues.rs` — `gitlab` added to the `use super::{…}` list, then
one guard at the top of `dispatch`:

```rust
// Driver choice by tracker: a payload naming another tracker is served by that driver.
if payload
    .get("tracker")
    .and_then(Value::as_str)
    .map(str::trim)
    == Some(gitlab::issues::KIND)
{
    return gitlab::issues::dispatch(ctx, tag, payload).await;
}
```

`server/src/services/source_control/discovery.rs` — `use super::gitlab;`, then one arm in the
provider loop:

```rust
// Driver choice by provider: a forge with a driver reads its own sign-in.
if probe.kind == gitlab::KIND && probed.status == "available" {
    providers.push(forge_item(probe, &probed, gitlab::cli_auth().await, false));
    continue;
}
```

Two existing tests asserted that GitLab has no driver, and now name a provider that still has
none (`azure-devops`): `a_host_with_no_github_driver_is_reported_as_unsupported` in
`server/tests/services_pull_requests.rs` and
`an_unregistered_provider_is_refused_without_quoting_the_forge` in
`server/tests/services_source_control.rs`. Both keep their original intent.

## Methods and behaviour

| Method | Behaviour |
| --- | --- |
| `pullRequests.list` | One REST page per project (`state`, `order_by=updated_at`, `with_labels_details`, `wip`, `labels`, `not[labels]`, `author_username`, `reviewer_username`, `approved_by_usernames[]`), then one GraphQL read for the approval state and the pipeline state REST does not carry. A cursor is a page number and a full page is the sign more exists. The driver answers only for a host whose projects are all GitLab's. |
| `pullRequests.listStats` | `MERGE_REQUEST_STATS` GraphQL for the line counts, as the original reads them rather than counting diff lines. |
| `pullRequests.filterOptions` | `labels`, `authors` (project users) and `references` (`#n` issues and `!n` merge requests). |
| `pullRequests.summary` | REST detail plus the GraphQL counts and list state. |
| `pullRequests.preview` | The REST row alone. |
| `pullRequests.routing` / `routingIdentity` | `user` names the viewer and the numeric account id a reference is checked against. |
| `pullRequests.detail` | REST detail, identity, GraphQL stats, checks, merge capabilities from `projects/<p>?license=false`, the label permission, and either the maintainer-edits read (an open fork) or the source-branch read (closed or merged). `baseComparison`/`behindBy` come from `diverged_commits_count`. Each extra is best-effort, so one unknown field on an older host cannot lose the rest. |
| `pullRequests.checks` | The merge request's own pipeline, replaced by its stages when the host reports every one of them. |
| `pullRequests.activity` | Notes and discussions (10 pages each), commits with `with_stats=true`, and the award emoji of the merge request and of every note in one GraphQL pass; each comment's URL is `<web_url>#note_<id>`. |
| `pullRequests.changeBreakdown` | `diffStats` per file, with the legacy `/changes?access_raw_diffs=true` counter as the fallback an older host needs. |
| `pullRequests.threadComments` | One whole discussion; GitLab's own system notes are not comments in it. |
| `pullRequests.diffFileContents` | Both sides read raw at the merge request's own `base_sha` and `head_sha`. |
| `pullRequests.reviewerCandidates` / `labelCandidates` | Project users with the requested reviewers first and the author dropped; project labels with an applied label the project no longer lists kept. |
| `pullRequests.runAction` | `glab mr merge --auto-merge=false --yes [--squash] --sha <head>`, `enable-auto-merge` with `--auto-merge=true`, `ready`/`draft` as `update --ready|--draft`, `close`, `reopen`, `rebase`; `disable-auto-merge` posts `cancel_merge_when_pipeline_succeeds`; `delete-branch` refuses the default branch and a head that moved; `revert` opens a new merge request and cleans its branch up if that fails. |
| `pullRequests.update`, `comment`, `updateComment`, `replyToThread`, `setThreadResolution` | `PUT`/`POST` on the merge request, its notes and its discussions, with only the fields the payload carried. |
| `pullRequests.submitReview` | Line comments as discussions with the original's position record (`base_sha`, `head_sha`, `start_sha`, `position_type: "text"`, `old_path`, `new_path`, and `new_line`, `old_line` or both), then the body note, then the approval with `sha`. A request for changes joins the reviewers first, then posts the verdict. |
| `pullRequests.setReaction` | Added by name, removed by the reader's own award id, which is how GitLab deletes one. |
| `pullRequests.requestReviewers` | `reviewer_ids` is the whole list GitLab replaces, so the payload is merged into the ids already on the merge request. |
| `pullRequests.setLabels` | Each label looked up at `projects/<p>/labels/<name>?include_ancestor_groups=true` and refused when the project has none, then `add_labels`/`remove_labels`. |
| `pullRequests.stack`, `filesViewed`, `setFilesViewed`, `linkedThreads`, `reviewGuide`, `generateReviewGuide` | The constants the capabilities imply: no stacks, no host-held viewed marks (`viewedFiles: "environment"`), no linked threads in this family, and no model to write a guide (see Gaps). |
| `server.discoverSourceControl` | GitLab reports `available` from `glab --version` and its sign-in from `glab auth status`: the signed-in host and account, or `unauthenticated` with the original's `glab auth login` requirement. |
| `sourceControl.lookupRepository` / `cloneRepository` | `projects/<path>` answers the three clone URLs. A selector that names no host is read on the host `glab` itself would use, because the family's fallback host is read from a GitHub remote and never names a GitLab one. |
| `sourceControl.publishRepository` | The namespace is looked up by path for its id, then `POST projects` with `path`, `name`, `visibility` and `namespace_id`; the family adds the remote and pushes. |
| `issues.detail`, `comments`, `comment`, `update`, `setState`, `react`, `templates`, `candidates`, `create` | The tracker's REST paths (`projects/<p>/issues/<iid>` and below), with notes, label and state events, linked merge requests and awards joined into one detail, and a state change named by its `state_event`. |

Every tag still checks its scope in the family that owns it, and a payload that does not decode
still fails with the family's own `RpcInvalidPayload`.

## Gaps

- `issues.list` and `issues.linkedThreads` answer `IssueUnavailableError{reason:
  "tracker-unsupported"}` for GitLab. The list aggregates every tracker a project is bound to, so
  serving it needs more than a provider guard and would collide with the tracker worker's own
  rows; linked threads live in the orchestration database, which neither family owns.
- `pullRequests.generateReviewGuide` refuses: writing a guide needs a text generation model, which
  this server does not hold. `pullRequests.reviewGuide` still reports the head commit, so the page
  can say the guide is missing for the commit it is looking at rather than show a stale one.
- `pullRequests.filesViewed` / `setFilesViewed` cannot be host-backed: GitLab keeps a reader's
  viewed marks in the browser, which is what `viewedFiles: "environment"` tells the client.
- `pullRequests.stack` is always null: GitLab has no stacked merge requests.
- `threadComments` answers one whole discussion with no cursor, and each note's reactions empty:
  the activity read carries them for the whole conversation in one request, as the original does.
- `reviewThread.isOutdated` is always false; the original compares diff refs the REST discussion
  does not carry.
- No check logs, no check rerun, no watch fingerprint and no withheld-file diff: the original has
  none for GitLab either.
- `pullRequests.list` uses the REST list only. The original's GraphQL list path is not ported, so a
  search across hosts (`searchesOnHost: false`) is still the family's own filter.
- `sourceControl.star` / `starred` stay GitHub's: the original's GitLab provider has no star
  operation.
- The provider-seam methods the RPC families do not expose — `headBranchProbe`,
  `readChangeRequestTemplate`, `refineRepositoryIdentity`, `resolveLink`, `getDefaultBranch`,
  `checkoutChangeRequest`, `createChangeRequest` — are not ported; the git half of them belongs to
  the VCS family.

## Commands and results

All from `native/rust-rewrite`, one at a time, with `CARGO_PROFILE_DEV_DEBUG=0
CARGO_INCREMENTAL=0`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` | clean |
| `cargo test --locked -p t3-native-server --test services_gitlab` | 45 passed |
| `cargo test --locked -p t3-native-server` | 973 passed, 0 failed |
| `node tools/verify-gitlab.mjs` | 19 pinned shapes decode and re-encode with the original schemas |

`server/tests/services_gitlab.rs` fakes GitLab with one stub `glab` on PATH: it answers
`glab api <path>` from a file the test wrote, matches a GraphQL document against the first rule
whose pattern it holds, answers `glab mr` and `glab auth status`, and appends every call to a log
the write tests read back. Each test is told apart by its own `GITLAB_HOST`, the few reads that
need `glab`'s default host take turns under a lock, and git runs with
`GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1`. Nothing reaches the network and no
credential is ever written to a fixture, a diagnostic or a log line.
