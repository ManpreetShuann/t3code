# RUST-SWARM-ORCHSTORE: the orchestration store and its read RPCs

- ID: RUST-SWARM-ORCHSTORE
- Owner: swarm worker (Claude subagent), branch `swarm3/orchstore`
- State: **ready for review**
- Base SHA: 86a945cb
- Scope: `server/src/services/orchestration.rs` and `server/src/services/orchestration/`,
  against the pinned original in `apps/server/src/persistence/*`,
  `apps/server/src/orchestration-v2/{ProjectionStore,ProjectStore,Orchestrator,
  workflowScriptQuery,workflowFileRead}.ts`, `apps/server/src/ws.ts` and
  `packages/contracts/src/orchestrationV2.ts`.
- This is the foundation for the chat engine wave
  (`apps/server/src/orchestration-v2`, ~120k lines). It ports the persisted
  layer the engine sits on and the read RPCs that answer from it.

## Changed files

- `server/src/services/mod.rs`: one `pub mod orchestration;` line and one
  dispatch line before the final `scheduled::dispatch`. Nothing else.
- `server/src/services/orchestration.rs`: the method table, the payload
  decode, the scope check and the typed error replies.
- `server/src/services/orchestration/`
  - `db.rs`: opens `<stateDir>/statev2.sqlite`, applies `Sqlite.ts`'s pragmas
    in its order, and creates a fresh database from the captured schema.
  - `schema.sql` (generated, checked in): 221 DDL statements, separated by
    `--;`, in the order the original's migrations create them.
  - `migrations.tsv` (generated, checked in): the 126 `(id, name)` rows the
    ledger holds.
  - `events.rs`: the event log, `OrchestrationEvents.ts` plus V2's
    `EventStore`. Carries the original's SQL across, `restoredPayloadJson`
    included.
  - `receipts.rs`: the command receipts, `OrchestrationCommandReceipts.ts`
    plus V2's `CommandReceiptStore`.
  - `shell.rs`: `selectShellThreadRows` and the derived maps, then
    `shellFromState`.
  - `reads.rs`: titles, link metadata, worktree ids, the archived shell, the
    project shells, older settled threads, one turn item and a workflow
    script.
  - `projection.rs`: `getThreadProjection`.
  - `decode.rs`: the payload schemas of the owned methods.
- `server/fixtures/orchestration-schema.json` (generated, checked in): the
  `sqlite_master`, ledger rows and pragmas of a database the original's own
  migrations built.
- `server/fixtures/orchestration-wire.json`: 14 pinned replies, one or more per
  owned method, written by a test and decoded by the original's own schemas.
- `server/tests/services_orchestration.rs`: 14 tests plus 1 ignored.
- `server/tests/orchestration_store.rs`: 6 tests.
- `tools/orchestration-capture-schema.mjs`: the lever (see below).
- `tools/verify-orchestration.mjs`: decodes every pinned reply through
  `WsRpcGroup`.
- No edits to `auth/`, `lib.rs`, `main.rs` or any other worker's module.
- No `Cargo.toml` or `Cargo.lock` change: `rusqlite = "=0.37.0"` (bundled) and
  `serde_json` were already dependencies.

## The lever: the schema comes from the original, not from a hand copy

`apps/server/src/persistence/Migrations.ts` holds 126 migrations, several of
them data migrations that only matter to a database the original already
wrote. Porting them one by one would be a wave of its own and could not be
checked.

`tools/orchestration-capture-schema.mjs` runs the original's own
`runMigrations()` against a temporary database, under the exact pragmas
`Sqlite.ts` sets, then dumps `sqlite_master` in creation order, the ledger rows
and the pragmas. It writes three artifacts, all checked in: `schema.sql`,
`migrations.tsv` and the fixture. `db.rs` replays `schema.sql` for a fresh
database and inserts the ledger rows, so a fresh Rust database has the same
schema and the same recorded history as one the original built.

```
cd /home/claude/w3-orchstore && node --experimental-strip-types --no-warnings \
  native/rust-rewrite/tools/orchestration-capture-schema.mjs \
  native/rust-rewrite/server/src/services/orchestration
# captured 126 migrations and 221 schema statements
# (the fixture is written to the same directory; move it to server/fixtures/)
```

With `-` as the first argument and a path as the second, the tool leaves the
migrated database in place instead of writing artifacts. The ignored test
`reads_a_database_the_original_built` uses that to prove the point the slice
was set for: the Rust store opens a database the original's TypeScript wrote,
reads its ledger, and answers the read RPCs from it.

```
cargo test --locked -p t3-native-server --test services_orchestration \
  reads_a_database_the_original_built -- --ignored
```

The fts5 shadow tables and `sqlite_sequence` are left out of the replayed
statements, because SQLite builds them itself; they still appear in the
resulting `sqlite_master`, which is what the parity test compares.

## Methods

| Method | Scope | Status |
| --- | --- | --- |
| orchestration.getThreadTitles | orchestration:read | implemented |
| orchestration.getThreadLinkMetadata | orchestration:read | implemented |
| orchestration.getThreadFamily | orchestration:read | implemented |
| orchestration.getWorktreeThreadIds | orchestration:read | implemented |
| orchestration.getArchivedShellSnapshot | orchestration:read | implemented, less `enrichProjectShells` |
| orchestration.getOlderSettledThreads | orchestration:read | implemented, page and counts |
| orchestration.getTurnItem | orchestration:read | implemented, legacy notice repair included |
| orchestration.getWorkflowScript | orchestration:read | implemented |
| orchestration.getThreadProjection | orchestration:read | implemented, less the fork prefix and `visibleTurnItems` |
| orchestration.searchThread | orchestration:read | not claimed: needs the in-thread find index |
| orchestration.searchThreads | orchestration:read | not claimed: needs the fts5 ranking of `ThreadSearch.ts` |
| orchestration.getTurnDiff | orchestration:read | not claimed: needs the checkpoint diff blobs |
| orchestration.getFullThreadDiff | orchestration:read | not claimed: same |
| orchestration.getNativeChildWork | orchestration:read | not claimed: needs the provider transcript reader |

A tag this family does not claim is not in `METHODS`, so `services::route`
answers `None` for it and the older lane keeps answering it. That is
deliberate: a typed error for a tag the old code already answers would be a
regression.

## What switching the RPC lane needs

`server/src/auth/rpc/service_lane.rs` has

```rust
fn answered_elsewhere(tag: &str) -> bool {
    matches!(tag, "server.probe" | ...) || tag.starts_with("orchestration.")
}
```

The `tag.starts_with("orchestration.")` arm sends every `orchestration.*` tag
to the older code in `auth/rpc.rs`. To switch the lane, narrow it to the tags
this family does not own:

```rust
    || matches!(
        tag,
        "orchestration.dispatchCommand"
            | "orchestration.launchThread"
            | "orchestration.stopWorkflow"
            | "orchestration.forceStopThread"
            | "orchestration.searchThread"
            | "orchestration.searchThreadStream"
            | "orchestration.searchThreads"
            | "orchestration.getTurnDiff"
            | "orchestration.getFullThreadDiff"
            | "orchestration.getNativeChildWork"
            | "orchestration.subscribeShell"
            | "orchestration.subscribeThread"
            | "orchestration.subscribeCommandOutput"
            | "orchestration.subscribePromptSuggestion"
    )
```

Two things the integrator should know before flipping it.

- `auth/rpc.rs` answers `orchestration.getThreadProjection` from the dormant
  fixture projection when `dormant_projection` is configured
  (`auth/dormant_projection.rs`), and that lane also fences every other
  `orchestration.*` tag with `Err(())`. A build that runs the fixture
  projection must keep `getThreadProjection` with the old lane; a build that
  reads the real `statev2.sqlite` should take it here. Decide per build, not
  once.
- `server/src/native_project_store.rs` is a different store with its own file
  (`native-projects.sqlite`, ids and titles only). It is not the orchestration
  projection and nothing here reads it. The project shells in the archived
  snapshot come from the real `projection_projects` table.

## Deviations and gaps

- **Where the database lives.** COMMON3 puts a module's state under
  `state_dir/<module>/`. This store uses the original's own path,
  `<stateDir>/statev2.sqlite` (`DATABASE_FILE`), because the point of the
  slice is to read the database the original wrote. Changing it would make
  that impossible.
- **An existing database is never migrated.** `Sqlite.ts` fails with
  `ServerOwnsDatabaseError` when a database is ahead of the build, and the
  original build owns its migration history. The Rust store opens an existing
  database as it stands and creates the schema only for a fresh one.
  `migration_head()` and `skipped_v2_migrations()` report what it found.
  Running migrations from Rust belongs to a later wave.
- **`pendingBackgroundTasks` is always `[]`.** `derivePendingBackgroundWork`
  (357 lines, plus `pullRequestWatchTasks`, `pendingBackgroundTurnItems`,
  `nativeTaskIdFromTurnItem`, `pendingTaskFromTurnItem`) is its own wave. The
  field is `Schema.optional(...).pipe(Schema.withDecodingDefault(...))`, so
  `[]` decodes. `blockedOnThreadWait` *is* derived, from
  `deriveBlockedOnThreadWait`.
- **`visibleTurnItems` is always `[]`.** That is the conversation projection,
  which the client can derive from `turnItems`; the dormant lane sends `[]`
  too.
- **A fork's inherited prefix is not read into `getThreadProjection`.**
  `readProjection` walks the fork chain and merges the source thread's items.
  A fork's own items are returned; the inherited ones are not.
  `visibleItemCountForShell` *does* account for the inherited prefix, so a
  shell row's `visibleItemCount` is right.
- **`getThreadProjection` passes stored payloads through.** The original
  decodes each payload and re-encodes it for the wire, which fills an optional
  key that has a null decoding default (`lastVisitedAt` and the like). Here
  the stored JSON is sent as it stands, so such a key is absent rather than
  `null` where the stored payload lacks it. `shellFromState`'s own null
  defaults *are* applied, because that projection is built field by field.
- **`enrichProjectShells` is not ported**, so a project shell's
  `repositoryIdentity` is `null` and no project icon is resolved from the
  workspace. `toShell` itself sends `null` there.
- **`threadPullRequestsOf`'s legacy fallback is not ported.** Migration 064
  (`CanonicalizeThreadPullRequestLinks`) canonicalized the stored links, so a
  current payload carries `pullRequests`. A payload that still has only
  `linkedPullRequest` reports `[]` rather than the one derived link, which
  would need the source-control host registry.
- **The prompt-anchor deduplication `append` does in memory is left out.** It
  only shrinks stored bytes; the read side's `restoredPayloadJson` is carried
  across in full, so a database the original wrote reads correctly.
- `getWorkflowScript`'s `fromOffset` and `tail` modes of
  `readContainedWorkflowFile` are not ported, because `readWorkflowScript`
  uses neither.

## Commands and results

```
cargo fmt --all --check                                             # clean
cargo clippy --locked -p t3-native-server --all-targets -- -D warnings  # clean
cargo test --locked -p t3-native-server                             # 909 passed, 0 failed, 3 ignored
cargo test --locked -p t3-native-server --test services_orchestration   # 14 passed, 1 ignored
cargo test --locked -p t3-native-server --test orchestration_store      # 6 passed
cargo test --locked -p t3-native-server --test services_orchestration \
  reads_a_database_the_original_built -- --ignored                  # 1 passed
cd /home/claude/t3code/packages/contracts && node --experimental-strip-types \
  --no-warnings .../tools/verify-orchestration.mjs
# Original TypeScript codecs accepted 14 pinned orchestration samples across 9 methods.
```

All builds ran with `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0`.

## Behaviour notes

- `selectShellThreadRows` is carried across as written, planner hints
  (`INDEXED BY`) included, because those hints are part of the specification:
  without them SQLite reads every run of a thread to find an active one. The
  test that runs each read on a fresh database proves every hint still names a
  usable index.
- `trim()` is called with `JAVASCRIPT_TRIM_WHITESPACE`, so SQLite folds the
  same whitespace set `String.prototype.trim` does.
- The worktree filter runs twice: the SQL form matches
  `orchestration_v2_projection_threads_worktree_path_key_idx` so the read
  seeks, and the Rust form re-checks each row, because SQLite's `lower()`
  folds only ASCII.
- An id list is bound as one JSON array and read with `json_each(?)`, which is
  what the original's `sql.in` compiles to for a long list.
- A connection is opened per request. `rusqlite::Connection` is not `Sync`, and
  these reads are short; a pooled reader belongs with the writes.
- The decode runs before the scope check, as the original's RPC server does,
  and a decode failure answers the method's own error tag.
  `OrchestrationGetWorkflowScriptError` carries no `message` on the wire (it is
  a getter on the class), which the verify script caught.
