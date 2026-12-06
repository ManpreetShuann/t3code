# RUST-SWARM-TRACKERS: the Linear and Jira issue trackers

- **ID:** RUST-SWARM-TRACKERS
- **State:** done, ready for integration (not pushed, no PR)
- **Branch:** `swarm3/trackers`
- **Base:** `86a945cb` (`feat(native): route the wave 2 service families`)
- **Closes:** RUST-SWARM-FORGE's first remaining gap — "Linear and Jira issues are not read".
- **Methods:** every `issues.*` method now answers for both trackers (`list`, `detail`, `comments`, `comment`, `create`, `update`, `setState`, `react`, `templates`, `candidates`). `issues.linkedThreads` still answers `IssueUnavailableError{reason: "tracker-unsupported"}`, by design: thread links live in the orchestration database.
- **Cargo.toml:** one new dependency, `pulldown-cmark = { version = "0.13.6", default-features = false }`, for the Markdown half of Jira's ADF conversion (the original uses remark + remark-gfm).

Ported from `packages/issue-tracker-linear` (`LinearApi.ts`, `LinearIssueTracker.ts`) and `packages/issue-tracker-jira` (`JiraApi.ts`, `JiraIssueTracker.ts`, `adf.ts`), against the contracts in `packages/contracts/src/issue.ts`.

## New files

| File | Lines | What |
| --- | --- | --- |
| `server/src/services/source_control/standalone.rs` | 1165 | The shared seam. Decodes an `IssueRef`, resolves the project binding and the credential, picks the driver by tracker and host, guards writes (`read-only`) and capabilities (`reactions`, `internalComments`), maps a driver `Refusal` to `IssueUnavailableError`/`IssueOperationError`, adds the envelope fields (`tracker`, `host`, `scope`, `projectId`, `projectTitle`, `writable`, `capabilities`) and merges a bound tracker's rows into `issues.list`. |
| `server/src/services/source_control/linear.rs` | 1496 | The Linear driver: the twelve GraphQL documents composed from shared fragments, `authorization: <key>` (no `Bearer`), and every mapper (states in board order, reactions, comments, history → events, attachments → linked pull requests, templates, candidates, the issue filter). |
| `server/src/services/source_control/jira.rs` | 1991 | The Jira Cloud driver: REST v3 over basic auth on an `https://*.atlassian.net` origin, the JQL builder with the original's reference retry, the parallel detail reads, the dev-status PR panel, transitions, `createmeta`, assignable paging, labels. |
| `server/src/services/source_control/jira/adf.rs` | 679 | ADF → Markdown, and `has_unwritable_content` (the 19 node types and 5 marks Markdown cannot keep, merged cells, multi-block cells, nested task lists). |
| `server/src/services/source_control/jira/markdown.rs` | 850 | Markdown → ADF on top of pulldown-cmark, through an mdast-shaped intermediate tree so remark's grouping is reproduced. |
| `server/tests/services_source_control_trackers.rs` | 1470 | 21 behaviour tests against a stub `curl`; writes the credential store itself, so no connect probe and no network. |
| `server/fixtures/source_control-trackers-*.json` | — | 8 pinned wire files: 7 replies (one per family, Linear and Jira detail both) and 3 typed refusals. |
| `tools/verify-source-control-trackers.mjs` | 55 | Decodes every pinned file with the original's own Effect schema from `WsRpcGroup.requests`. |

Unit tests inside the new modules: 9 (`linear.rs`), 15 (`jira.rs`), 12 (`adf.rs`), 14 (`markdown.rs`), 3 (`standalone.rs`).

## Hook edits in shared files

Four files were touched, all small, all listed here.

| File | Lines | What |
| --- | --- | --- |
| `server/src/services/source_control.rs` | +6 | Three `#[path]` `mod` declarations: `jira`, `linear`, `standalone`. |
| `server/src/services/source_control/trackers.rs` | +25 / -2 | `linear_api_url` and `basic_auth` made `pub`; `ProjectBinding` gained `account_id`; new `pub struct Credential` and `pub fn credential(state_dir, tracker, account_id)`, which reads the account a binding names, else the tracker's first. |
| `server/src/services/source_control/issues.rs` | +22 / -46 | Four hooks and one deletion. (1) `dispatch` tries `standalone::dispatch` first and returns its answer when it owns the tag. (2) the `issues.list` arm wraps the GitHub answer in `standalone::merge`. (3) `ListInput` gained `assigneeId`, and `jira_only` now asks `standalone::narrows_to_jira_fields`, so `assigneeId` and `assigned-or-authored` narrow a listing to the tracker as the original's `jiraOnly` does. (4) the old "bound tracker is listed as unreadable" block, its `.chain(bound)` and `fn trackers_host` are gone, because the merge now answers for real. |
| `server/tests/services_source_control.rs` | +34 / -12 | `a_bound_standalone_tracker_is_named_as_unreadable` became `a_bound_standalone_tracker_is_read_through_its_own_driver`: same path through the real `issueTrackers.connect`/`bindProject`, now asserting `configured: true`, live capabilities and a readable `issues.detail`. |

Nothing else in the module was edited, so the GITLAB and BITBUCKET workers' own hooks in `issues.rs` and `trackers.rs` should merge without conflict apart from the import line.

## Behaviour

| Method | Linear | Jira |
| --- | --- | --- |
| `detail` | `T3Issue` with one comment page, then `T3Viewer`. States come from the issue's team in board order (state-type order, then position); `closeReason` is `completed`/`canceled`. Reactions group by first-seen emoji, the viewer counted but never named in `actors`. History rows become `state-changed`, `labeled`/`unlabeled`, `assigned`/`unassigned`, `renamed`. Only GitHub and GitLab attachments become linked pull requests. | Four reads in parallel (issue with `expand=transitions,changelog`, the newest comment page, `mypermissions`, `myself`), then the undocumented `/rest/dev-status/latest/issue/{summary,detail}` panel when the summary counts one. `states` is the current status plus every transition target, deduped by name in category order. `viewerPermissions.labels` follows `EDIT_ISSUES`. Panels: priority, parent, subtasks, linked issues, attachments, `issueType`, `commentAudiences` for a Service Management project. |
| `comments` | Cursor is Linear's `endCursor`, read backwards as the original does. | Cursor is a `startAt` count, `orderBy=-created`; `nextCursor` stops at `total`. |
| `templates` | The team's `templates`, with `templateData` parsed for title, labels and assignee. One with form fields becomes an `externalTemplates` link to `linear.app/team/{key}/new?template={id}`. | `createmeta/{project}/issuetypes`, every non-subtask type offered as a template. |
| `candidates` | The team's labels and the workspace's `issueLabels`, members, with `truncated` when either has another page. | By `kind`: `issue-types` from the project, `states` from `project/{key}/statuses`, `labels` from the JQL autocomplete (or `/rest/api/3/label` paging without a query), `assignees` from `user/assignable/search` with `startAt` paging. |
| `create` | `issueCreate` on the bound team; labels matched by name against the team's and the workspace's labels, assignee by handle, name or email. | `POST /rest/api/3/issue` with the type resolved from `createmeta` (the first non-subtask type when none is named), the body converted to ADF. |
| `comment` | `commentCreate`. An `internal` audience is refused by the seam: Linear has no internal notes. | `POST .../comment`; in a Service Management project a `sd.public.comment` property marks the note internal unless the audience is `public`. Asking for an internal note in a non-Service-Management project is refused with the original's sentence. |
| `update` | `issueUpdate`. | Reads the issue first: a description Markdown cannot keep is refused rather than flattened (`has_unwritable_content`). |
| `setState` | The team's workflow state by name. | A transition by its own name, else by target status; several moves reaching one status are refused and named. |
| `react` | `reactionCreate`, or the viewer's own reaction found and `reactionDelete`d. A comment subject is proved to belong to the issue first. | Refused by the seam: Jira Cloud's API has no reactions. |
| `list` | One `T3Issues` page per bound team, `T3Viewer` first when the listing is narrowed; filter built from state, involvement, labels, assignee, terms. | One `search/jql` page per bound project key, with the full JQL builder: `project`, `statusCategory`, involvement, labels, `assignee`, `issuetype in (…)`, `status in (…)`, `text ~`, `ORDER BY`. A raw `jql:` query is passed through, its own `ORDER BY` kept. |

Every scope of a binding is read, and a scope that fails is named in `errors` as `projectTitle (SCOPE)` while the others still answer. A tracker with no saved credential is one `configured: false` row and one error, with no request made.

## Commands and results

All from `native/rust-rewrite`, one at a time, with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` | clean |
| `cargo test --locked -p t3-native-server` | 610 lib + 20 main + 21 `services_source_control_trackers` + 43 `services_source_control` + the rest: 0 failed, 1 ignored (run twice) |
| `cargo test --locked -p t3-native-server --lib source_control` | 99 unit tests passed |
| `UPDATE_SOURCE_CONTROL_FIXTURES=1 cargo test … --test services_source_control_trackers` | rewrites the 8 pinned wire files from the live replies |

Wire contract, run from `packages/contracts` so `effect` resolves:

```
node --experimental-strip-types --no-warnings \
  native/rust-rewrite/tools/verify-source-control-trackers.mjs
```

Result: 10 lines of `Original TypeScript codec matched …` — 7 replies against their tag's `successSchema` and 3 refusals against `issues.detail`/`issues.react`'s `errorSchema` (`IssueOperationError` with and without a `reason`, `IssueUnavailableError`). The codec is `Schema.toCodecJson` and the check is decode-then-encode compared with the file, so a key the contract does not know fails as loudly as a missing one. Every fixture passed first time.

No test touches the network and none uses a real credential: `curl` is a stub script on PATH that answers from rule files and logs argv plus the request body, the Linear API URL is pointed at `https://linear.test/graphql`, the Jira site is `acme.atlassian.net`, and the credential store is written straight into the test's own `state_dir`. Nothing is written outside the temp directory. No credential reaches a diagnostic, a fixture or a log line.

## Divergences from the original

- **`retryAt` is never set.** The original reads Linear's and Jira's `Retry-After`/`X-RateLimit-Reset` headers. This family's transport (`curl --include` parsed by `transport::parse_http`) keeps the status and the body and discards the headers, so a rate-limited refusal carries the sentence but no `retryAt`. The contract has it optional.
- **GFM autolink literals.** pulldown-cmark does not recognise a bare `https://…` or `user@host` in text as a link, where remark-gfm does; such text stays plain in the ADF. Explicit `<https://…>` and `[text](url)` links convert.
- **Task `localId`.** A checklist item's `localId` is derived from the item's byte offset in the Markdown, not its UTF-16 offset. The ids are opaque to Jira, so only their digits differ from the original's.
- **Object key order.** `serde_json` is built without `preserve_order`, so a request body's keys go out alphabetically rather than in the original's declaration order. Both are valid JSON to Linear and Jira; only the wire bytes differ.
- **ADF escaping** is hand-written character scanning rather than the original's lookahead regexes, which Rust's `regex` has no equivalent for. The escaped set and the round trip are covered by `adf.rs`'s and `markdown.rs`'s unit tests, including a Markdown → ADF → Markdown trip.
- **One project.** Inherited from RUST-SWARM-FORGE: the lane is one project, the id the client names, so a binding is read for that id alone.

## Noted in the base, not changed

- `issues.rs`'s GitHub driver names its operations after its own functions (`"getIssue"`) where the original names the RPC method, and says "An update needs at least one field." where the original says "Nothing to change.". The two new drivers follow the original. Changing GitHub's wording means editing another worker's file, so it is reported here instead.
- A listing narrowed by `assigneeId` or `assigned-or-authored` now skips GitHub, as the original's `jiraOnly` does. Before this branch GitHub ignored both filters and answered its own rows anyway.

## Remaining gaps

- **`issues.linkedThreads`** still answers `IssueUnavailableError{reason: "tracker-unsupported"}` for every tracker: the links live in the orchestration database, which this family does not own.
- **One page per scope per call**, as elsewhere in the family: `issues.list` reads a single page from each bound team or project key and merges them.
- **Jira's `jsdPublic`** decides a comment's `internal` flag; a comment the API does not mark either way reads as public, as the original assumes.
- **A Linear write reads its team each time**, as the original does: there is no cache on either side, so a write that needs label or assignee ids pays for one `T3Team` read.
