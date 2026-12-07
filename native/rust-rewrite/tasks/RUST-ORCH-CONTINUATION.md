# Ordinary generated turn continuation

The opt-in native projects preview runs up to two generated turns per seeded
thread over the existing routes. Stopped turns consume a slot. It runs no real
provider and does not change the first-send admission rules or catalog access.

## Ledger

| Step | Evidence required |
| --- | --- |
| Admit the next run | Matched terminal reusable provider, authoritative thread/item order, fresh input and exact replay, atomic projections and one scoped Start |
| Prepare and deliver Start | Prior terminal history stays untouched; lease binds this specific command, run, provider and attempt before either adapter operation |
| Complete and interrupt | Provider turn ordinals advance for the same provider thread; attempt ordinal stays 1 on each fresh run; completion and Stop settle the exact current turn |
| Serve multi-turn history | Exact durable result by command; chronological completed-only pages; rejected and interrupted runs do not manufacture assistant content |
| Enable in native projects | Several sends, both terminal paths, stale and duplicate commands, history reload, and the legacy-mode regression pass through the existing native client |

## Ordering and provider binding

The pinned original creates a new root, attempt, and checkpoint scope for a
new run but retains the reusable provider thread's native identity. Its run
ordinal is thread-wide, provider turn ordinal is scoped to the provider
thread, and attempt ordinal is scoped to the run. A user item obtains its
ordinal from the thread-wide item high-water mark, not from the run ordinal.
Provider ingestion has separate item ordering, so it must not assume that
the most recent user item was first.

Reference: pinned `Orchestrator.ts` (ordinary dispatch and
`nextTurnItemOrdinal`), `ProjectionStore.ts` (item ordinal query) and
`RunExecutionService.ts` (provider-terminal binding and item allocation).

Generated completion and Stop both queue a checkpoint intent. The dormant
writer can enqueue behind a matching untouched checkpoint, but does not run,
acknowledge or skip it. Ordinary outbox ordering still blocks delivery until
the preceding work is resolved.

The internal second-turn fixture has an explicit no-file admission policy.
Within the admission transaction it records the exact predecessor checkpoint
as cancelled, not completed; it does not change ordinary outbox priority.
The second-turn proof binds the command, native thread, ready session,
prior terminal, and current Start lease before preparing or delivering.

The isolated fixture now exercises Complete and Stop on the second turn.
Terminal reads account for the exact proven first-turn records rather than
letting an unrelated or active predecessor disappear from the snapshot.
History reads reuse the durable outcomes; completed rows get dense ordinals,
so a stopped first turn does not create an empty position before the second.
The headless native client drives both orders (Complete then Stop, and Stop
then Complete) using the same Send, Stop, and history routes as the desktop.
