# ORCH-THREAD — Stage B event-only lifecycle slices

Base: `097f8ee6fccbb9f1744f17e8905fc6d2751c75d7`. Owner: Dot.
Status: partial implementation; the original RPC readiness gate stays closed.

Ported only the event-only cases of `Orchestrator.ts::dispatchThreadMutation`:
pin/unpin, pinned and active reorder, tag toggle, auto-settle toggle,
interaction mode, unsnooze, unsettle, and issue link/unlink. Keep the original
whole-thread event payload and provider instance, including no-op updates that
still emit an event.
Ordering and tags preserve the specified activity timestamps. A pin promotes a
force-settled or snoozed thread, and a raced reorder does not reactivate an
unpinned thread. The unsettle command distinguishes an omitted anchor from
explicit null and restores a supplied timestamp in canonical UTC. Issue
link/unlink supports archived threads, normalizes tracker identity per the
original codec and key comparison, and preserves Jira automatic-link suppression
after unlink without suppressing a manual or agent relink. No external issue
tracker calls are made.

Source references: the pinned `apps/server/src/orchestration-v2/Orchestrator.ts`
thread mutation guards and event selection, and `packages/contracts/src/`
`orchestrationV2.ts`, `baseSchemas.ts`, `threadTags.ts`, and `issue.ts`. The keyed
projection command already validates the envelope. The slice additionally
validates fields consumed by its cases and rejects before allocating an event
ID on failure; existing `Rejection::Dispatch` carries the original error
class, not the TypeScript implementation's free-form cause text.

## Checks

- `cargo test --offline --locked -p t3-native-server --test orch_thread -j2`:
  all 4 tests passed after a clean build in a dedicated tmpfs target with
  incremental compilation and debug info disabled. The suite covers full
  event wire expectations for all 11 commands, malformed fields/state refusals,
  and both the unclaimed archive and RPC readiness guards.
- `node --experimental-strip-types --no-warnings tools/verify-orch-thread.mjs`:
  all 24 command/event pairs round-trip with the original Effect codecs.
- `git diff --check`.

Still unclaimed: archive/unarchive/delete cascades, settle and auto-settle
commands, snooze validation and recovery, visit/mark unread, metadata and
PR link mutations, runtime and model selection (including policy limits
and provider detach), and tool override session effects. None of those can
be represented by silently omitting related events or effects. No live
providers, UI changes or end-to-end RPC parity claimed.
