# RUST-SWARM-BITBUCKET: Bitbucket Cloud and Data Center drivers

- **ID:** RUST-SWARM-BITBUCKET
- **Owner:** swarm worker (Bitbucket drivers)
- **State:** ready for review
- **Branch:** `swarm3/bitbucket`
- **Base SHA:** `86a945cb`
- **Methods:** 27 of 27 host-facing `pullRequests.*` methods for each provider,
  plus the three forge-family reads (`sourceControl.lookupRepository`,
  `cloneRepository`, `publishRepository`) and `server.discoverSourceControl`.
- **Cargo.toml:** unchanged. No new dependency: the drivers reach both hosts
  through `curl` as a child process, the way `pull_requests/gh.rs` reaches
  `gh`, so nothing new had to be linked in.

Ported from `packages/source-control-bitbucket` (Cloud, REST v2 on
`https://api.bitbucket.org/2.0`) and `packages/source-control-bitbucket-server`
(Data Center, `/rest/api/1.0` plus the `git`, `comment-likes`, `branch-utils`
and `build-status` plugin roots). Before this change every non-GitHub host
answered `provider-unsupported`.

## Changed files

### New, owned by this slice

- `server/src/services/pull_requests/bitbucket_http.rs` — the REST transport
  and credential resolution both providers share: `Credential` (bearer access
  token, or basic email + API token for Cloud; bearer HTTP access token for
  Data Center), settings-then-environment precedence, the `trusts()` check that
  refuses a URL off the configured host, `--include` response parsing, Cloud
  `values`/`next` paging and Data Center `limit`/`start`/`isLastPage` paging,
  and `failure()`, which turns a status into the original's typed error
  (`401|403` → `cli-unauthenticated`, `404` → `not-found`, else an operation
  error carrying the host's own message).
- `server/src/services/pull_requests/bitbucket_json.rs` — every Cloud and Data
  Center mapper (`toActor`, `toState`, `decodeCommentsJson`,
  `buildReviewThreads`, `decodeActivitiesJson`, `decodeCommitsJson`,
  `toBuildStatus`, the veto projection, the emoticon table, the Data Center
  diff rewrite) and the contract emitters both drivers share.
- `server/src/services/pull_requests/bitbucket.rs` — the Cloud driver, and the
  family's single `route()` entry point that picks a driver by provider.
- `server/src/services/pull_requests/bitbucket_server.rs` — the Data Center
  driver: optimistic concurrency (`version` on every write), the merge check
  with its vetoes, auto-merge, the build-status plugin, the comment-likes
  plugin, task/thread resolution, and the branch and git plugins behind
  `update-branch` and `delete-branch`.
- `server/src/services/source_control/bitbucket.rs` — the forge-family driver:
  `locator`, `read_repository`, `create_repository` and `probe_auth`.
- `server/tests/services_bitbucket.rs` — 21 tests (see below).
- `server/fixtures/bitbucket-pull_requests.json`,
  `server/fixtures/bitbucket-source_control.json` — 17 pinned wire samples.
- `tools/verify-bitbucket.mjs` — decodes each sample with the original Effect
  schema of the method that answers it.

### Hook edits, where each module picks its driver by provider

Kept to the smallest self-contained shape so that the GITLAB and TRACKERS
workers can add theirs at the same places without a textual conflict.

- `server/src/services/pull_requests.rs` — four `mod bitbucket*;` lines, and one
  `bitbucket::route(...)` arm in `run()`'s final branch, before `target_of`
  spends a GitHub credential on a host `gh` cannot answer for.
- `server/src/services/pull_requests/projects.rs` — `with_a_driver` now matches
  `"github" | "bitbucket" | "bitbucket-server"`.
- `server/src/services/pull_requests/reads.rs` — one `bitbucket::list_host(...)`
  branch in the `unsupported` arm of the listing, a merge loop for its rows, and
  one `bitbucket::stats(...)` branch in `list_stats`.
- `server/src/services/source_control.rs` — one `mod bitbucket;` line.
- `server/src/services/source_control/repository.rs` — one Bitbucket branch each
  in `lookup`, `prepare_clone` and `publish`, plus a `From` impl so the driver's
  three URLs become the family's `CloneUrls`.
- `server/src/services/source_control/discovery.rs` — one
  `bitbucket::probe_auth(...)` call in the branch for a provider with no
  executable to probe.

### One shared fixture updated, because a hook changed the reply

- `server/fixtures/source_control-discovery.json` — the `auth` of the
  `bitbucket` and `bitbucket-server` rows. With nothing configured the original
  reports `unauthenticated` with its setup hint, and Cloud always names
  `bitbucket.org` as its host; the pinned reply still had the `unknown`/`None`
  placeholder from before any Bitbucket driver existed. Two fields on each of
  two rows; nothing else in that file was touched.

## Decisions worth knowing

- **`server/src/bitbucket_server_merge_checks.rs` is neither reused nor
  edited.** It projects a veto list into `{mergeability, blockers, mergeHint}`
  with a `KnownCopy` whitelist of veto text. The original maps a veto to a
  required check that has not passed, inside `PullRequestCheck`, and emits no
  `blockers` or `mergeHint` at all — so that file does not match the original it
  would have to stand in for, and reusing it would have put a shape on the wire
  that the contract does not carry. The Data Center driver maps vetoes itself in
  `bitbucket_json.rs::server_merge_check`. The file is left exactly as it was.
- **A Data Center project must declare `"provider": "bitbucket-server"` in the
  change-request register.** `provider_for_host` only maps `bitbucket.org` to
  `bitbucket`, and a Data Center instance has no well-known host, so the host
  cannot be guessed. `projects::entry` already accepts a declared provider.
- **The transport is family-local.** `source_control::transport` is private to
  the forge family and COMMON3 forbids sharing across families, so the
  change-request drivers carry their own `curl` runner, as `gh.rs` already does.
- **Parity-preserving refusals** where the originals implement nothing:
  reactions on Cloud, labels on both, host-stored viewed files, stacks, Cloud
  `diffFileContents`, and a reaction on the Data Center change request itself
  (that host only takes one on a comment). `filesViewed`, `labelCandidates` and
  `threadComments` answer empty; `stack` answers null.

## Parity fixes made while writing the tests

Each of these was found by reading the original again beside the Rust:

- A Cloud or Data Center comment written on a file belongs in the conversation
  too, as a `review-comment` keeping that path. Both mappers had been dropping
  it, so a reviewer would have seen an empty conversation.
- A Data Center thread on the change request as a whole now goes out as
  `overviewThreads`, not inside `reviewThreads`, whose contract requires a
  non-empty `path` — the merged list would have failed to decode in the client.
- A Cloud participant is a review only once it carries `participated_on`, and
  its `reviewState` is the host's own word for the verdict, not an uppercased
  one. A Data Center verdict's id is `activity:{id}`, and its state is
  lowercase.
- Threads and thread comments no longer claim `commentCount`, `canResolve`,
  `canEdit`, `reviewUrl` or `editedAt`, none of which the originals report;
  `canResolve: true` in particular would have offered a resolve button to a
  viewer who cannot resolve.
- A Data Center anchor is read off the root comment, as the original reads it,
  and the thread's side follows the original's rule (`FROM`, or a removed line
  with no `TO`); `srcPath` is only preferred on the left side.
- Cloud `probeAuth` reports from the credential when the host does not confirm
  it (`unknown` with "An access token is configured." / "An API token is
  configured.", the API-token account being the configured email), names
  `bitbucket.org` even with nothing configured, and reads the account as
  `username ?? display_name ?? account_id`. Data Center `probeAuth` reports the
  host's own words for a refusal or an unreachable instance, and discovery turns
  `unauthenticated` with a configured host into `unknown`, as the original's
  `makeDiscovery` does, because Settings show only the setup hint otherwise.
- Cloud `activity` reads the change request once, not twice.

## Tests

`server/tests/services_bitbucket.rs`, 21 tests. No network and no credential:
`curl` is a stub shell script on a temp `PATH`, answering from ordered rule
files the test writes, and the token is a made-up string in a temp state
directory. `PATH` and the `T3CODE_BITBUCKET_*` variables belong to the whole
process, so one `GATE` mutex serialises the tests.

| Test | What it holds to |
| --- | --- |
| `a_cloud_change_request_reads_its_detail_through_the_rest_api` | the whole detail shape, the bearer header, no token in a query |
| `a_cloud_host_with_no_credential_names_what_it_needs` | `cli-missing` with the original's requirement text, and no request made |
| `a_credential_the_host_refuses_is_reported_as_unauthenticated` | `cli-unauthenticated` with its requirement text |
| `an_email_and_api_token_sign_in_with_basic_auth_from_settings` | settings precedence and the base64 basic header |
| `a_cloud_merge_sends_the_strategy_and_reads_the_summary_back` | `rebase_fast_forward` and `replyWithSummary` |
| `cloud_refuses_what_bitbucket_does_not_have` | the four refusal texts and the empty answers |
| `a_cloud_comment_and_a_thread_resolution_go_out_as_the_original_sends_them` | the comment and resolve URLs, and a thread id that is not a comment id |
| `a_cloud_activity_builds_one_thread_per_inline_remark` | root/reply grouping, the deleted comment left out, commits oldest first |
| `a_data_center_change_request_reads_its_detail_with_vetoes_and_builds` | vetoes as required checks, build statuses, auto-merge, the ms stamp |
| `a_data_center_merge_carries_the_version_the_host_reported` | `?version=4`, `strategyId`, a token read from settings |
| `a_data_center_action_the_host_does_not_offer_is_refused` | the unsupported-action text |
| `a_data_center_reaction_goes_through_the_comment_likes_plugin` | the plugin URL, and the refusal for the change request itself |
| `a_data_center_activity_splits_the_file_threads_from_the_overview` | `reviewThreads` vs `overviewThreads`, resolution, comment urls |
| `a_data_center_review_posts_its_remarks_and_then_its_verdict` | the anchor fields and the participant status |
| `the_listing_browses_a_bitbucket_host_through_its_own_driver` | the provider row, the viewer, one entry, and `listStats` |
| `a_host_with_no_bitbucket_driver_still_answers_the_original_refusal` | a GitLab project still answers `provider-unsupported` |
| `the_forge_family_looks_up_a_bitbucket_repository` | the clone URLs by link name |
| `a_bitbucket_repository_that_is_not_there_says_so_without_quoting_the_host` | the typed forge refusal |
| `the_forge_family_creates_a_data_center_repository_in_its_project` | `POST projects/{KEY}/repos` |
| `discovery_reports_the_bitbucket_sign_in_it_probed` | both providers' `auth` |
| `the_pinned_samples_are_what_the_drivers_answer` | the fixtures cannot drift from the drivers |

The last test writes the fixtures again when `T3_PIN_BITBUCKET=1` is set, and
otherwise fails with that hint, so a pinned sample and the driver that produced
it stay in step. A temp path and a reading's clock are replaced with fixed
values first.

Unit tests live beside the code: 7 in `bitbucket_http.rs`, 12 in
`bitbucket_json.rs`, 3 in each driver and 6 in the forge driver.

## Checks

- `cargo fmt --all --check` — clean.
- `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` —
  clean.
- `cargo test --locked -p t3-native-server` — 588 unit tests and every
  integration test pass, the 21 Bitbucket ones included.
- `node --experimental-strip-types --no-warnings tools/verify-bitbucket.mjs` —
  17 of 17 samples round-trip through `Schema.toCodecJson` of the method that
  answers them, so an extra, missing or mistyped field would have been caught.
- `tools/verify-pull_requests.mjs` and `tools/verify-source-control.mjs` still
  pass, the updated discovery reply included.

## Gaps

- `pullRequests.filterOptions` stays GitHub-only. Bitbucket contributes no label
  or author options, and the original's Bitbucket providers expose no
  `listFilterOptions`, so a Bitbucket-only workspace sees an empty filter list.
- A Bitbucket list entry bypasses `matches_filters`: the host does the filtering
  it can (state, involvement, BBQL query) and the remaining GitHub-shaped
  filters are not re-applied in the server.
- `pullRequests.threadComments` answers an empty page for both providers.
  Neither host pages a single thread's comments; the original has no such read
  either, and the whole thread already arrives with the activity.
- Cloud `diffFileContents` is refused. Cloud has no per-file-at-a-revision read
  in the original; Data Center answers it from the raw file on either side.
- Data Center media (attachment bytes behind `fetchMedia`) is not ported. The
  comment body keeps the attachment URLs rewritten to absolute ones, so a client
  that can reach the host still loads them.
