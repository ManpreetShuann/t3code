# ORCH-RUN — first stop decision slice

Base `097f8ee6fccbb9f1744f17e8905fc6d2751c75d7`. This is a pure
decision layer, not a live-provider or transport parity claim.

- Reproduce the normal `dispatchRunInterrupt` event/effect shape after a
  resolved, running root turn and matching live session: completed interrupt
  request item, stable URI-encoded item identity, provider instance on the
  event, storage-wide ordinal with loaded-item floor, and exact process-bound
  provider interrupt outbox request. The plan does not settle the run before
  its provider terminal.
- Keep the `thread.stop` receipt-only no-op for a deleted thread, from
  `dispatchThreadStop`. Missing, foreign or live threads do not take this arm.
- Reject unsupported or unresolved states without allocating an event or
  enqueueing an effect. The runtime/store must supply the live session capability
  and next ordinal under the thread lock. A projection alone is not authority to
  interrupt a provider.
- References: original `apps/server/src/orchestration-v2/Orchestrator.ts`
  (`dispatchRunInterrupt`, `dispatchThreadStop`, `nextTurnItemOrdinal`),
  `packages/provider-core/src/server/IdAllocator.ts`,
  `packages/contracts/src/orchestrationV2.ts`.

Synthetic verification target:
`cargo test --locked --offline -j2 -p t3-native-server --test orch_run`.
Passed all 4 targeted tests (plus `cargo fmt --all --check` and
`git diff --check`).

Open: pre-provider and lost-session settlement, queue hold/related background
work, local/remote subagent stop, provider terminal ingestion, restart handling,
force-stop RPC and enabling command ownership after full transactional coverage.
Neither dispatch command nor force-stop RPC is claimed by this increment.

## Pre-provider interrupt

The isolated pre-provider branch of `dispatchRunInterrupt` now plans the
request/result signal pair, optional running workspace-preparation settlement,
then the attempt, root node, and run updates in the original order. It emits no
provider request and records the original thread-wide unsettled start/restart
cancellation fence. It declines competing active runs, superseded attempts,
running provider turns, delegated/held work, and unrelated pending items rather
than accidentally settling them. The runtime still needs to supply a locked,
complete snapshot and atomically commit events with the fence. Lost session,
superseded restart, delegated stop and routing are still out of scope.

Targeted `orch_run` suite passed all 6 tests.
