# ORCH-SUBS: bounded thread replay decision

This source-only slice ports the replay decision from original `ThreadStream.ts`
and the adjacent `subscribeOrchestrationV2Thread` checks in `ws.ts`, pinned at
`02d727552763da9f5440b9c96271f8152dae2454`.

- No client cursor is a fresh snapshot. Ahead and pruned cursors require a
  snapshot; an idle thread already at its own high-water can replay nothing.
- Preflight checks stored event count and raw payload bytes before loading
  replay; retained creation replaces replay only while a current shell exists.
- Final check repeats pruning against the latest watermark, counting final
  projected items and UTF-8 encoded JSON bytes. Limits are 128 items and
  1 MiB separately for raw and encoded data (inclusive).
- A requested completion marker is exactly `{"kind":"synchronized"}`, separate
  from the replay budget. The future caller must emit it after the initial
  snapshot or replay, before live events.

No claim of the RPC, snapshot reconstruction, event loading, trimming,
coalescing, unknown-event conversion, live buffering or provider execution.
The helper takes actual cursors from a future store caller, does not invent
a snapshot sequence, and preserves high-water when projected events are sparse.

Verified on the isolated lane with a fresh Cargo target:
`cargo test --locked --offline -j2 -p t3-native-server --test orch_thread_replay`
passed all four synthetic tests. No WebSocket or live-provider test was run.
