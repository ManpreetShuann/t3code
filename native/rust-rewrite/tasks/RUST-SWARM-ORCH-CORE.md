# RUST-SWARM-ORCH-CORE: Stage A of the chat engine

- ID: RUST-SWARM-ORCH-CORE
- Owner: swarm worker (Claude subagent), branch `swarm4/orch-core`
- State: **ready for review**
- Base SHA: `4c0d3f7d`
- Goal: a full Rust port of t3code with 95% UI and server parity. ORCH-CORE is
  Stage A of `tasks/RUST-ORCH-PLAN.md`: the types, the two seams and the
  dispatch scaffold every later engine slice builds on, plus a compiling stub
  for each of the nine Stage-B slices so that no Stage-B worker ever edits a
  shared file.
- Methods answered: **0 of 0**. Stage A owns no RPC method. `orch_engine::owns`
  is false for every tag, `orch_engine::dispatch` returns `None`, and the
  server's behaviour is exactly what it was at the base. That is deliberate:
  the plan's whole reason for a blocking Stage A is that it changes nothing
  while nine slices are built on top of it.
- Gate for Stage B: this commit's SHA.

## Changed files

Shared files, two lines in all:

- `server/src/services/mod.rs`: one `pub mod orch_engine;` and one
  `orch_engine::dispatch` line before the final `scheduled::dispatch`.
- `server/src/auth/rpc/service_lane.rs`: the `answered_elsewhere` arm for
  `orchestration.*` now also asks `orch_engine::owns(tag)`, so a tag reaches
  `route` once a Stage-B slice claims it. Behaviour today is unchanged, because
  `owns` is false for every tag. Logged here as the brief requires.

Own files:

- `server/src/services/orch_engine.rs`: the family's module list, `owns`,
  `dispatch`, the `orchestration.dispatchCommand` entry and `command_reply`.
- `server/src/services/orch_engine/`
  - `ids.rs`: 25 branded id newtypes, `Timestamp`, and `IdAllocator` (seeded
    for a test, random for the server), which is what lets a decider be pure.
  - `command.rs` + `commands-client.tsv` + `commands-internal.tsv`: the 80
    commands and their strict decode.
  - `event.rs` + `events.tsv`: the 50 domain events, `EventBase`, `EventKind`
    with its record target and freshness rule, `StoredEvent`, `EventQuery`.
  - `turn_item.rs` + `turn-items.tsv`: the 27 turn-item types and their decode.
  - `effect.rs` + `effects.tsv`: the 18 effect requests, the replay-safe split,
    `PendingEffect` with the original's deterministic id, `CancelUnsettled`.
  - `plan.rs`, `decider.rs`: what a decider returns and what it is handed.
  - `state.rs`: `ThreadState`, `StateFilter`, the record accessors.
  - `projector.rs`: the fold, `applyToProjection` arm for arm.
  - `reactor.rs`: the `Reactor` trait. No reactor ships this wave.
  - `store.rs`: the `Store` trait, `CommandReceipt`, `CommitInput`, `Committed`.
  - `commit.rs`: `replay`, `commit_command`, `record_rejection`.
  - `outbox.rs`: the `Outbox` trait and the lease protocol's signatures.
  - `errors.rs`: the 13 `OrchestratorV2Error` members, `RuntimeMode` and its
    ranking, `Invalid`, `StoreError`.
  - `provider.rs` + `adapter-events.tsv`, `provider_registry.rs`: Dot's seam.
    **Provisional**, pending open decision 6.
  - `fake.rs`: `FakeAdapter`/`FakeSession` (a scripted adapter) and
    `MemoryStore` (an event log, receipt table and effect queue in memory).
  - 20 Stage-B stubs: `decide_thread`, `decide_message`, `decide_run`,
    `launch`, `session`, `turn_start`, `turn_control`, `ingest`,
    `subscribe_thread`, `subscribe_shell`, `command_output`,
    `prompt_suggestion`, `search_stream`, `checkpoint`, `workflow`, `handoff`,
    `context_transfer`, `delegate`, `fork`, `guest`.
  - `dispatch.rs`: `ROUTING`, all 80 commands to their slice, written once so
    no Stage-B slice edits it; `command_path_ready`; `decide`.
- `server/tests/orch_core.rs`: 33 tests.
- `server/fixtures/orch-core-wire.json`: 40 pinned samples.
- `tools/orch-core-capture-catalog.mjs`: generates the six TSVs from the
  original schemas, and exports `catalogs()` so the verify script compares
  against the same derivation.
- `tools/verify-orch-core.mjs`: the node check.

`Cargo.toml` is unchanged. The `Store`, `Outbox`, `ProviderAdapter` and
`ProviderSession` traits use the local `BoxFut` alias instead of `async_trait`,
as the plan asks, so nine Stage-B workers cannot collide in it.

## Decisions taken (defaults pending Manu/Dot)

Each is the brief's instructed default. None has been signed off.

1. **The carve-out is taken.** `services/orch_engine.rs` plus
   `services/orch_engine/**` is its own family, separate from ORCHSTORE's
   `services/orchestration/**`. Cost: one line in `services/mod.rs::route`, the
   same line every family gets. `TASKS.md` still needs a `RUST-ORCH-*` row per
   slice with that boundary; this worker does not own `TASKS.md`.
2. **One fold, in `orch_engine/projector.rs`.** `services/orchestration` was
   read and holds no fold of its own: it answers `getThreadProjection` from the
   projection rows sqlite already holds (`orchestration/projection.rs`), so
   there is nothing to drift from. Its files were not edited; the engine
   consumes it read-only through the `Store` trait, which ORCH-READ2 can keep
   changing in parallel.
3. **`ids.rs` defines the newtypes.** `services/orchestration` defines none —
   it keeps ids as `String`, because it only passes them to SQL — so there was
   nothing to re-export.
4. **One Stage A worker.** This commit's SHA gates Stage B.
5. Section 4's scope stands as a set of named gaps; see below.
6-9. **Dot's seam is written as section 2.1 specifies and marked provisional**
   in `provider.rs`'s own module doc. `acp_*.rs`, `provider_probe.rs`,
   `services/provider.rs` and `main.rs` were not touched. The members of the
   original interface that section 2.1 leaves out are listed under Gaps, so
   Dot's sign-off has the whole delta in one place.

## Deviations from the plan's sketches, and why

1. **A command, event, effect, turn item and adapter event is a typed envelope
   over a validated body, not a Rust struct per variant** (plan 1.1, 1.2).
   The authoritative definition of each is a `Schema.Struct` in TypeScript,
   and between them they carry well over a thousand fields the engine passes
   through untouched. A Rust mirror would be a second source of truth Rust
   cannot derive from, and the first contract change would silently
   desynchronize it — the plan's own risk 1, bought for nothing. Instead
   `tools/orch-core-capture-catalog.mjs` generates the field lists from the
   original schemas into six TSVs the Rust side includes, the decode refuses an
   unknown variant, an unknown field and a missing required field from those
   lists, and the keying fields are parsed into their own id types. The ids,
   not the payloads, are what the engine routes on.
2. **No `Decider` trait** (plan 1.4). Nothing stores a decider, nothing swaps
   one at runtime, and `dispatch.rs` names each slice's function directly. The
   contract is a free function with the `decider::Decide` signature.
3. **`thread.deleted` does not clear the aggregate** (plan 1.6 says it does).
   The original puts it in the group that replaces `projection.thread` with the
   payload, and the payload carries `deletedAt`; the read path is what treats
   such a thread as absent. Following the original keeps a deleted thread's
   history foldable, which a purge effect needs.
4. **`Rejection` has no `ProviderInstanceDisabled` or `WorktreeRestore` member**
   (plan 1.3 sketched both). Neither is in `OrchestratorV2Error`: the first is
   `ThreadManagementProviderInstanceDisabledError` (`ws.ts` line 2263) and the
   second belongs to `workspace/restoreMissingWorktree.ts`. Each is its own
   slice's to add. `Rejection::Unsupported` was added instead, for a command
   this port decodes but does not carry out; it reaches a client as
   `OrchestratorCommandRejectedError`, because the original has no tag for it.
5. **`events.tsv` carries the type strings alone.** All 50 members carry the
   same base fields plus `payload`, so writing them 50 times buried the one
   thing the file is for. The capture tool asserts that invariant instead, with
   `EventBase`'s field list written out because the original does not export it.
6. **Counts the plan states that the contracts disagree with.** 23 turn-item
   types is 23 union members over 27 `type` strings; 17 adapter event types is
   18 union members over 17 strings (`turn.terminal` has a success member and a
   failure member). The TSVs carry the string counts, which is what a decode
   needs.

## Bug found and fixed in this slice's own draft

`StoredEvent::to_wire` left `commandId` out when it was `None`.
`OrchestrationV2StoredEvent.commandId` is `Schema.NullOr`, not
`Schema.optional`, so a provider-raised event has to carry an explicit `null`;
the base's own optionals are the other way round. The two are invisible in Rust
and the node check is what catches them, which is why one pinned stored event
has no command id.

## Gaps

Recorded refusals from the plan's section 4, unchanged:

- Per-driver adapters (`ClaudeAdapterV2.ts` 16,533 lines, `CodexAdapterV2.ts`
  10,209). Only `fake.rs` and whatever Dot registers exist.
- The workflow step DSL, hooks, pools and the forge.
- `textGeneration/**`: no model call. The `thread-title.generate` effect has no
  handler yet; ORCH-OUTBOX owns the placeholder. A placeholder title is visible
  in the UI, so it is a parity gap a screenshot will catch.
- The six reactors. The `Reactor` trait ships and `reactor::reactors()` is
  empty.
- `legacy/LegacyV1ThreadImporter.ts` and `ThreadImportService.ts`.
- `mcpApps` and `mcpSignIn` on `ProviderSession`.

New to this slice:

- **The decode does not check a field's own type.** `commandId` and the
  aggregate's thread id are parsed and required non-empty; every other field is
  checked for presence only, and a number where the original wants a string
  reaches the owning slice's typed accessor. Those accessors
  (`str_field`, `opt_bool_field`, `id_field`, …) name the field they refuse.
  Closing this properly means generating the field types too, which is worth
  doing only if a slice finds it matters.
- **`ProviderSession` omits 12 optional members of the original**, each absent
  member meaning the capability is not advertised:
  `hasPendingBackgroundWork`, `hasPendingBackgroundWorkForThread`,
  `nativeTurnKept`, `getModelContextWindow`, `canReuseContextUsage`,
  `normalizeThreadLoadModelSelection`, `stopTask`, `awaitBackgroundTasks`,
  `uploadFeedback`, `mcpApps`, `mcpSignIn`, and the adapter's own `retired`.
  All are optional in the original, so adding one later breaks no caller.
  `nativeTurnKept` and `backgroundTasksEndWithProcess` are open decision 9 and
  need Dot's answer before ORCH-TURN settles a cut-off turn.
- **`ThreadState` has no `visibleTurnItems`.** It is derived from `turnItems` by
  `localVisibleTurnItems`, the client derives it too, and
  `services/orchestration/projection.rs` already records the same gap. One gap
  in one place beats two half-ports.
- **`projector::apply_pull_request_link` compares the stored
  `host`/`repository`/`number` triple case-insensitively**, where the original
  compares canonical keys from the source-control host registry, which resolves
  an authority out of the link's URL. A link stored under a non-canonical host
  would not match. Same gap as `services/orchestration/shell.rs` records for
  `threadPullRequestsOf`. ORCH-THREAD owns the `thread.pull-request.*` commands
  and the registry port with them.
- **`fake::MemoryStore` accepts a `StateFilter` and ignores it**, answering the
  whole aggregate. A filter only narrows what is read, so that is a superset and
  correct for a decider; it is the one place the test store is less than the
  sqlite one.
- **14 commands the plan's Stage-B section does not name** are routed to the
  slice that owns their neighbours, so the plan can be corrected rather than
  guessed from `dispatch.rs`:
  - ORCH-THREAD (13): `thread.issue.link`, `thread.issue.unlink`,
    `thread.link-origin.adopt`, `thread.project.adopt-folder`,
    `thread.pull-request.link`, `thread.pull-request.unlink`,
    `thread.pull-request.sync`, `thread.pull-request.watch`,
    `thread.pull-request-link.sync`, `thread.pull-request-watch.sync`,
    `thread.pull-request-watch.checks-reopen`,
    `thread.title.regeneration.complete`, `thread.workspace.move`.
  - ORCH-MESSAGE (1): `runtime-request.delivery.fail`, next to
    `runtime-request.respond`.
- **No parity claim.** Stage A ships no decider, so nothing here says the engine
  behaves like the original on any command. The plan's risk 1 mitigation — a
  pinned event list per command — is each Stage-B slice's test to write.
- **No real turn.** The e2e gate is ORCH-TURN's and uses `fake.rs`.

## Tests

`server/tests/orch_core.rs`, 33 tests. The ones worth naming:

- `the_catalogs_hold_the_contract_surface`: 59 client commands, 21 server-only,
  50 events, 18 effects, 27 turn items, 17 adapter event kinds, no repeats.
- `every_command_variant_decodes_strictly`: all 80 variants, with every field
  and with the required ones alone; an unknown field refused; each required
  field refused when dropped. 160 decodes and about 480 refusals.
- `the_aggregate_keying_matches_the_original_switch`: the three groups of
  `Orchestrator.ts::commandThreadId` pinned, and the two commands that carry a
  second thread id the original does not key on checked by hand.
- `every_event_type_decodes_and_round_trips`, `every_effect_request_decodes_strictly`,
  `every_turn_item_type_decodes_strictly`, `every_adapter_event_decodes_strictly`.
- `a_stored_event_always_carries_a_command_id`: the `NullOr` above.
- `the_effect_split_is_eleven_and_seven`.
- `the_fold_replays_a_history_the_way_the_original_does`: a hand-written
  30-event history covering every arm of `applyToProjection` that is not a
  plain upsert.
- `the_active_provider_thread_follows_the_latest_opened_row`: a queued
  placeholder does not become the active provider thread, and a later `thread.*`
  event replaces the whole row, pointer included.
- `one_command_id_commits_once_and_then_replays`,
  `a_command_that_writes_nothing_still_records_a_receipt`,
  `a_rejected_command_id_is_rejected_the_same_way_again`,
  `a_command_id_reused_on_another_thread_is_a_conflict`,
  `a_commit_enqueues_effects_once_and_cancels_what_the_plan_names`.
- `the_routing_table_covers_the_command_catalog_exactly`.
- `the_scaffold_answers_nothing_yet`: `owns` false for every tag, `dispatch`
  `None`, and all 80 commands decide to `None`.

## Commands and results

From `native/rust-rewrite`, with `CARGO_PROFILE_DEV_DEBUG=0
CARGO_INCREMENTAL=0`:

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | clean |
| `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings` | clean |
| `cargo test --locked -p t3-native-server` | 1384 passed, 0 failed, 3 ignored |
| `cargo test --locked -p t3-native-server --test orch_core` | 33 passed |

From `<worktree>/packages/contracts`:

| Command | Result |
| --- | --- |
| `node --experimental-strip-types --no-warnings ../../native/rust-rewrite/tools/orch-core-capture-catalog.mjs` | 59/21/50/27/18/18 rows, byte-identical to the committed TSVs |
| `node --experimental-strip-types --no-warnings ../../native/rust-rewrite/tools/verify-orch-core.mjs` | 40 samples accepted, 6 catalogs match |

The suite was 1351 before this slice; `orch_core.rs` adds 33 and no existing
test changed, which is the measurement behind "the server behaves as it did".

`tools/verify-orch-core.mjs` checks four things: the six TSVs still equal what
the original schemas derive; the 20 pinned `dispatchCommand` payloads, the
success reply and the two wrapped failures decode and re-encode with
`WsRpcGroup.requests.get("orchestration.dispatchCommand")`'s own payload,
success and error schemas under `onExcessProperty: "error"`; the four pinned
stored events decode and re-encode with `OrchestrationV2StoredEvent`; and each
of the 13 rejection wire shapes carries exactly the fields its
`Schema.TaggedError` declares in `Orchestrator.ts`, `cause` aside, which is a
`Schema.Defect` and so not on the wire.

Two things that check found, both fixed: `thread.unsnooze.reason` is
`Schema.Literal("user")`, not free text, and a thread visit's `opens` is the
`OrchestrationV2ThreadOpens` struct, not a count. The second would have passed
a decode silently, because `LenientThreadOpens` turns a shape it cannot read
into `null` rather than failing the thread; re-encoding the sample is what
caught it.

## For the Stage-B workers

- Branch from this commit.
- Fill in your own `OWNED_COMMANDS` to turn your commands on, and your own
  `OWNED_TAGS` to turn your RPC tags on. `orch_engine::owns` and
  `dispatch::command_path_ready` are the unions of those lists, so the engine
  claims `orchestration.dispatchCommand` only once every command slice has
  landed. Nothing outside your own files changes, `dispatch.rs` included.
- `fake::MemoryStore` is a working `Store`: seed an aggregate with `seed`,
  commit through `commit::commit_command`, and read back `events()`,
  `enqueued()` and `cancellations()`. `fake::FakeAdapter` is a scripted
  `ProviderAdapter`; its session plays the script on `start_turn` and logs the
  calls the engine made.
- Seed `ids::IdAllocator::seeded([..])` to pin a full event sequence, and
  assert `issued()` to catch a record nobody meant to create.
