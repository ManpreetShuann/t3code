# Rust rewrite task ledger

**Start here if you're contributing alongside Dot.** The target is
`manpreets-code` at `02d727552763da9f5440b9c96271f8152dae2454`.
The integration branch is `rust-rewrite`. The original branch is read-only.
See [progress](PROGRESS.md) for shipped changes and the [UI](UI-PARITY.md)
and [provider](PROVIDER-PARITY.md) ledgers for what counts as parity.

## Completed desktop implementation

| Area        | Delivered                                                            | Commit       |
| ----------- | -------------------------------------------------------------------- | ------------ |
| Git actions | Selected paths, checked branches and manual GitHub pull request form | `0f7d78a1f7` |
| Files       | Text editing, draft recovery and pre-save file checks                | `1c8d55fb0d` |
| Sidebar     | Activity and thread groups from device preferences                   | `befd21cdaa` |
| Shell       | Split terminals, composer commands and thread navigation history     | `0489f67ec2` |
| Queue       | Edit, reorder, cancel and send now for idle threads                  | `5db9e30d23` |

The desktop can also promote a queued text prompt into a running turn on a
capable session (`ed54b76ef9`). The server accepts same-model text only.
Recovery for a completed target or explicit decline is implemented in
`f71d8c1b82`. Ambiguous delivery, visual comparison, real provider validation
and steering with attachments remain open.

- `10de77cacc` adds the Linux bundle and isolated settled-history import.
- `0f5cc48abf` adds workspace image and Markdown previews.
- `249c72968d` adds project actions, workspace defaults and composer file handling.

## Claim board

| ID             | Task                                                             | Owner / state                                                              | File boundary and evidence                                                                                                                                                                                                                                                                                                                                                       |
| -------------- | ---------------------------------------------------------------- | -------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| RUST-GIT-02    | Parse local Git numstat for the status pipeline                  | Complete. Five parser tests pass                                           | New `server/src/git_numstat.rs`, `server/tests/git_numstat.rs`, optional new `server/fixtures/git-numstat-*`, and `tasks/RUST-GIT-02.md` only. See the brief below.                                                                                                                                                                                                              |
| RUST-ACP-01    | Connect ACP setup and sessions to the native provider flow       | Dot; in progress                                                           | Rust ACP runtime, server provider RPC, and native Providers screens. Native draft create/list/rename/remove, fixture streaming/Stop, restart/replay, selectable seeded load/resume, two test model choices and explicit fixture-only permission choices and project-owned disabled local draft CRUD work; original settings, live sessions and in-progress recovery remain open. |
| RUST-UI-01     | Collect comparable launch-thread screenshots and review controls | Dot; blocked on a working graphical host                                   | Follow [CAPTURE.md](CAPTURE.md). Preserve matching fixture, dimensions, scale, theme, fonts and interaction state. Headless tests are not visual evidence.                                                                                                                                                                                                                       |
| RUST-COMPAT-01 | Verify pinned web/mobile client startup on Rust                  | Dot; original resolver/session verified in Node, browser/mobile UI not run | [Boot sequence and acceptance gate](CLIENT-STARTUP-PARITY.md). Pinned resolver/session complete ready, probe, shell, welcome and bounded thread fetch/replay on a live fixture; run unchanged browser UI next.                                                                                                                                                                   |

An **unassigned** row is not permission to start overlapping work. Ask Manu
or the integrator to assign an ID and fill its file boundary first.
The integrator maintains this shared board after reviewing a handoff.

## Contributor workflow

1. Fetch the latest `rust-rewrite`, read the assigned row, and work from
   that exact head on a separate branch, for example
   `contrib/rust-git-02`. Give Manu the task ID and base SHA when starting
   so Dot can see the claim. Keep the assigned file boundary.
2. Keep `tasks/<ID>.md` on your contributor branch as your work log. Record:
   ID, owner, state (**claimed**, **blocked**, or **ready for review**),
   base SHA, changed files, implemented behavior, exact commands and results,
   and remaining gaps. Update that file as the task proceeds, not other
   task rows or `PROGRESS.md`. Use local synthetic/disposable data.
3. Run the assigned checks and give Manu the tested commit SHA plus branch
   name (or a patch if the branch is local). Do not push directly to
   `rust-rewrite` or `manpreets-code`, force-push, merge, deploy, or handle
   real provider credentials. Do not claim parity from a compile or mock test.
4. The integrator reviews scope and tests, rebases or applies the patch onto
   current `rust-rewrite`, verifies the combined build and records the
   integration SHA here. **Done** means integrated and verified, not merely
   a commit on a contributor branch. Report blockers without expanding scope.

## RUST-GIT-02 brief: inert numstat parser

Port the NUL-separated numstat input used for local working-tree line counts.
Compare the pinned original in
`apps/server/src/vcs/GitVcsDriverCore.ts` (local status numstat reader and
`parseReviewNumstat`) with the Rust `DiffStat` input in
`server/src/git_status.rs`. Keep the public helper pure: supplied bytes in,
validated per-file data out. Do not add app commands, endpoints, Git process
execution, network access, or a new dependency. Do not edit the existing
Rust Git status projection; the integrator will connect it later.

Tests: ordinary counts, empty input, binary markers, renamed paths, spaces,
tabs/newlines in paths, malformed/truncated frames, and overflow or size
bounds. Keep original behavior where supported; document any deliberate
stricter rejection. It is fine to generate input fixtures by running Git in
a repo you created specifically for the test, without opening any other repo
from the app. Include an independent Rust integration test that imports
the new module and does not edit `server/src/lib.rs`.
From this directory run:

```sh
cargo test --locked --offline -p t3-native-server --test git_numstat
git diff --check
```

Do not expand to review diff/change-type classification in this task.
