# ORCH-MESSAGE: queued order increment

Base: `097f8ee6fccbb9f1744f17e8905fc6d2751c75d7`.
Reference: pinned original `02d72755`, `orchestration-v2/Orchestrator.ts`
`dispatchQueuedRunReorder` and `QueuedRunOrder.ts`.

Implements the pure `queued-run.reorder` decider: ordering by position then
ordinal, automatic completions preceding ordinary messages when positions are
rewritten, guards against moving notification/completion rows or inserting
before a completion, and exact one-based position changes as `run.updated`
events. Event order and untouched payload fields are preserved. A move that
produces no change emits no event, so the integrated commit path can keep its
receipt-only semantics. Refuses invalid or incomplete projected rows rather
than treating an unknown message as ordinary. The original's time interleave
need not be reproduced here because it preserves relative order within each
of the two partitions, which the reorder arm separates before emitting.

This is a bounded pure decision slice: not enabled as public RPC by itself,
does not create messages or invoke providers, and does not claim wire or
end-to-end parity. `queued-run.cancel/start`, intake, launch, all other
ORCH-MESSAGE commands, and pinned wire fixture validation remain open.

## Plain queued text edit

Pinned reference: `dispatchQueuedRunEdit` and the `queued-run.edit` contract
in original `02d72755`. The regular owner-authored text-only edit writes
`message.updated` then (if projected) `turn-item.updated`, using the same
clock, link IDs and provider as the queued run. Text is preserved verbatim;
attachments, existing context and selection-following metadata are unchanged.
No effects run. Rejects nonqueued runs, missing/ambiguous or cross-thread
rows, guest and automatic deliveries, and whitespace-only edits before
allocating an event ID. This subset intentionally also refuses attachment
replacement (cleanup/reference checks), context/model changes, workflow
scripts, slash commands, parked steering and structured output until those
runtime/schema branches are implemented. This does not enable public RPC.
