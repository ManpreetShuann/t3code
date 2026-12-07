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

## ACP wire continuation gates

The opt-in wire composer still exposes one turn. Two independent test seams
cover the next step without enabling a second Send on the desktop:

- The in-memory ACP peer can accept a second prompt on the same owned
  session after a natural end or an exact wire-confirmed cancel. Test turns
  keep a strong native thread reference and explicit null native turn
  references. The app turn IDs and reply IDs are distinct.
- The disposable SQLite admission tests stage exactly one ordinal-two
  Start behind a settled wire first turn. They prove the prior wire
  identity, record its untouched checkpoint intent as cancelled, and
  replay the second command receipt without writing or delivering a turn.

A test-only backend path now joins admission and delivery. It retains
the exact live adapter and session after the first turn settles, claims
the second Start once, projects ordinal-two Running, acknowledges that
lease, and observes the peer's correlated reply and terminal frames.
Tests exercise this after both natural completion and confirmed Stop;
they also verify that replay does not redeliver and that the first
outcome and second Running record survive reopening the fixture database.

An isolated backend completion path also persists the exact second
reply, provider completion, root settlement, and checkpoint intent in
one SQLite transaction. Both predecessor outcomes are exercised. A late
projection failure rolls back the reply and provider completion, leaving
the second run Pending; exact results survive database reopen without
sending another prompt. No checkpoint is captured.

Second-turn confirmed Stop, history through the authenticated routes,
and a tested native composer remain gates. The native wire preview still
exposes one turn. Do not reuse a saved session across process restart.

The isolated wire backend also confirms and saves a second Stop on
the same held ACP session. The tests keep a natural terminal buffered
or hold it until an exact cancel is observed, without relying on a
wall-clock race. An already buffered natural finish can complete without
creating Stop intent; a natural finish after cancel does not confirm
Stop. A late SQLite failure rolls back the Stop acknowledgement and all
terminal facts without redelivering the process-bound effect. Verified
interruption remains readable after reopening, not resumable.

An explicit `--wire-two-composer` mode wires the bounded two-turn backend
to the native client without altering the existing one-turn mode. It
retains a settled first turn's exact session only until the second command
is admitted. The first result stays readable if second delivery fails.
Completed-only history is dense, and an exact replay never sends a new
prompt. The opt-in requires a fresh, disposable catalog and the same
loopback authentication; it never restores a provider session or runs a
live model.
