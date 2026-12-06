# Single-thread transaction foundation

The existing event append can now join a caller-owned SQLite transaction. Its
standalone entry point still opens and commits its own transaction, returning
the same event envelope and sequence. The new single-thread commit helper
composes the command receipt, events, required projection callback, queued
effects, and effect cancellations in one transaction on the original schema.

This helper is **not wired** to an RPC, the engine Store, or an effect worker.
The original transaction unit tests use disposable state directories and a
projection probe. Notifications are explicitly after-commit work.
Fork/merge-back and cross-thread plans are outside this helper's scope; the
full engine also needs normalization and the original projection semantics.

This pass separately adds the ordinary queued-run cancellation decision. It
updates the queued run and its linked attempt/root-node records. Guest,
delegated, and notification deliveries stay out of this slice. No runtime
provider or desktop behavior is claimed by these backend changes.

The lifecycle projection test now uses the validated raw SQLite snapshot to
guard against an intervening edit, even when its timestamp did not change.
The accepted event, receipt, and original-schema projection survive reopen
and decode through bounded command replay. These helpers remain disconnected
from RPC and the generic engine Store. The replay adapter caps event count
but does not cap individual payload sizes in the older EventStore reader.

The scripted roundtrip test resolves a synthetic provider session and checks
the first-turn adapter envelope. It starts the fake, normalizes two ordered
assistant text updates, commits their events, and reopens SQLite to verify the
final transcript after replay. It exercises the seams together but does not
wire session acquisition, an effect worker, GUI chat, Stop, or a live provider
through the new engine.
