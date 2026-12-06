# ORCH-OUTBOX — existing-schema lease and worker slice

Base: `097f8ee6fccbb9f1744f17e8905fc6d2751c75d7`, Wave 4 integration.
Owner: Dot's outbox lane. Boundary: `outbox_sqlite.rs`, `worker.rs`, and
`server/tests/orch_outbox.rs`. No production registration changed by this slice.

## Implemented

- SQLite operations use the existing `orchestration_v2_effect_outbox` schema,
  do not create or migrate the database, and run off the async executor. The
  future event-store bridge can call `enqueue_in` and `cancel_in` on its own
  transaction and signal only after commit. Deterministic IDs converge.
- A single immediate transaction atomically claims one pending effect. The
  original ordering lanes isolate title work, block later work behind a delayed
  earlier effect, skip pending restart continuations for general workers, and
  allow conversation-only rewind past capture. The lease-owner comparison
  fences settle/retry/fail. Undecodable pending rows fail closed instead of
  blocking all later eligible effects.
- An explicit exclusive-startup reconciliation cancels the original's seven
  process-bound kinds and requeues only running rows of the eleven replay-safe
  kinds. Cancellation and settling can wake local waiters; a bounded polling
  fallback detects transitions committed through other connections.
- Seven-day pruning keeps failed rows and completed continuations still linked
  to an active recovery run. Single-step worker supports only injected
  non-provider executors; there are no real handlers or process launches.
  It gives each claim a unique lease, uses original capped retry spacing,
  and bounds delegated-stop execution to 30 seconds.

Reference: `apps/server/src/orchestration-v2/{EffectOutbox,EffectWorker}.ts`.
The test harness imports the two modules directly because Stage A did not
actually declare them in `services/orch_engine.rs`.

## Still open

The integrator can register the modules; event-store transaction wiring,
production handler dispatch, a worker supervisor, lifecycle/startup ownership,
and full original-provider retry/recovery behavior are not in this slice.
Do not start reconciliation while another process still owns this database.
This increment does not answer any RPC, expose capabilities to a client,
or establish end-to-end parity.

## Verification

- `rustfmt --edition 2024` on the three lane files and `git diff --check`: passed.
- `cargo test --locked --offline -j2 -p t3-native-server --test orch_outbox`
  on the old shared target failed while archiving the server library due to host
  ENOSPC, before compiling the new tests. Retried on the shared low-debug RAM
  target after fixing one test-only borrow, then all 10 Rust integration
  scenarios passed. The test harness exercised the captured original schema on
  disposable SQLite databases and only injected synthetic handlers. An additional
  Python SQLite run checked five claim predicate cases against the captured DDL.
