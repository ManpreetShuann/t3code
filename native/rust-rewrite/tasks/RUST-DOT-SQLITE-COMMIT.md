# Single-thread transaction foundation

The existing event append can now join a caller-owned SQLite transaction. Its
standalone entry point still opens and commits its own transaction, returning
the same event envelope and sequence. The new single-thread commit helper
composes the command receipt, events, required projection callback, queued
effects, and effect cancellations in one transaction on the original schema.

This helper is **not wired** to an RPC, the engine Store, or an effect worker.
Its tests use disposable state directories and a projection probe, not the
production projection writer. Notifications are explicitly after-commit work.
Fork/merge-back and cross-thread plans are outside this helper's scope; the
full engine also needs normalization and the original projection semantics.

This pass separately adds the ordinary queued-run cancellation decision. It
updates the queued run and its linked attempt/root-node records. Guest,
delegated, and notification deliveries stay out of this slice. No runtime
provider or desktop behavior is claimed by these backend changes.
