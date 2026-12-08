# Rust port: verified evidence snapshot

Snapshot: Dec 7, 2026, at Rust revision `870e74fe2c757f817b42f6404723bc97b0948d64`.
Reference: `manpreets-code` at `02d727552763da9f5440b9c96271f8152dae2454`.

This is not a completion percentage. [Progress](PROGRESS.md) records tested
increments; this snapshot separates what those checks prove from what the
product still needs to demonstrate. The status column in [the UI acceptance
ledger](UI-PARITY.md) is an older snapshot, not a current count of screens.

| Axis | Evidence at this snapshot | What advances it |
| --- | --- | --- |
| Native workflow | The opt-in ordinary synthetic client exercises a local project/thread, send, provisional output, Stop and history. A fresh Rust listener and lease recover completed turns and the settled Stop receipt. The stopped request and reply stay out of history. Generated and wire lanes are separate fixtures. | Exercise the same workflow through the shared Rust orchestration path with representative interruption, reconnect and recovery cases. |
| Original HTTP and WebSocket contracts | The static HTTP inventory matches **13 of 86** original method/path registrations; 73 are unmatched. It reports 40 Rust registrations overall, including native and fixture paths. A match establishes registration only, not default availability or behavior. The baseline's 245 WebSocket tags are a separate inventory; the single HTTP upgrade path does not measure them. Covered pinned codecs and Node resolver/session startup are fixture evidence, not an unchanged web or mobile app run. | Record scope requirements, default and opt-in availability, and original-client behavior for each method. Start the unchanged web and mobile clients and exercise reconnect and history. |
| Live providers | **0 verified end-to-end live-provider flows**. The built-in synthetic peer and pinned wire tests establish selected protocol behavior only. | In an explicitly authorized isolated environment, verify one real provider through native open, send, stream, permission decision, Stop and reconnect/replay, then test others against their own capabilities. |
| Native screens and visual parity | Native catalog Quick Switch and General, Appearance and Keybindings surfaces exist, but **0 actual original/native screen pairs have recorded scores**. The baseline's 47 renderer route files do not count panels, controls or states; headless tests and unpaired screenshots are not visual evidence. | Compare the same populated, empty, focused, busy and error states on a supported graphical host. Follow the capture rules and require at least 0.95 per representative pair plus interaction review. |
| Release and cutover | Git/worktrees, terminal and attachments, unchanged clients, migration, packaging and performance still need workflow-level release evidence. | Verify against disposable repositories and migration copies, launch packaged builds, and benchmark the same workflows and hardware against the original. |

## Dec 8 server-first checkpoint

Static audit at Rust revision `068225dccc992499e57afc1c58f1c3e250be6059`
compared to the pinned original: **16 of 86 original HTTP method/path
registrations have Rust matches; 70 do not**. The scan finds 51 distinct
Rust method/path registrations including native-only and fixture routes.
It does not measure WebSocket behavior (245 original tags), authentication
compatibility, or default availability. Recent generated loopback tests
cover original project, thread snapshot, and transcript reads. Synthetic
streaming, Stop and durable replay have separate acceptance paths, not
one ordinary unchanged-client server workflow.

Prioritize one loopback-only local server release candidate before desktop
polish. The acceptance test must start from an empty disposable store,
create a project and a thread via the original contract, stream and
complete one turn, stop a second turn, restart the Rust process, and reopen
the same saved project and thread via the original contract. It must prove
no duplicate committed turns and no promotion of stopped provisional text.
The normal client path must not infer identifiers from fixture seeds or read
a separate projection database to create the appearance of integration.
An explicitly selected synthetic provider is acceptable for this milestone;
default-route availability and real-provider verification remain separate
gates, as do migration of existing workspaces and full server parity.

## Verified on December 7, 2026: synthetic ACP session close

The opt-in, in-memory ACP preview performs best-effort close of the exact
owned session only after the final eligible turn has durably settled as
completed or interrupted. In two-turn modes the first settled turn, including
a confirmed interruption, retains the session for the second turn. The close
exchange is separate from the durable turn receipt: failure to confirm close
does not undo settlement or change the recorded result. This is not graceful
shutdown of the preview actor or cleanup of a live provider process. No real
provider or default route is enabled by this work.
Both terminal outcomes, retained-session reuse, replay after SQLite reopen,
and no Close after failed settlement are checked in the in-memory and
loopback suites (1,029 selected server unit tests, 25 CLI and 13 integration
tests passed; this does not verify a live ACP provider).

## Exact disabled ACP draft status

The native provider Details view checks the selected saved instance and
revision through the opt-in authenticated loopback API. It distinguishes
disabled, changed, and removed drafts; an empty or unrecognized response
does not count as a status. Reloading or changing details discards older
results. The store reads only that draft's revision and source, without
reading executable settings or starting a process. This is not installed,
authenticated, or runnable-provider evidence. It does not change the
composer's provider selection or the default server routes.
The generated native client round trip exercised disabled, stale and missing
against the Rust server; no graphical window or real provider was used.

## Verified on December 7, 2026: staged ACP preview terminal handoff

The opt-in staged preview could briefly report Running without text it had
already streamed: the wire worker cleared progress as the provider finished,
before the actor committed the terminal result. The natural-completion handoff freezes
only the exact turn's previously validated and published progress after a
validated natural completion. It neither publishes unseen text nor reports
Completed early. The actor exposes the final reply as Completed only after
durable settlement; once the active turn is retired, its provisional copy
is no longer visible. Stop, transport or validation errors, and failed
settlement do not leave the prefix visible as a completed reply. The change
is limited to staged synthetic previews, not ordinary provider execution;
it is not evidence of live provider behavior.
The buffered terminal and forced SQLite failure cases were tested separately,
and all four wire HTTP checks passed six additional parallel rounds.

## Verified on December 7, 2026: native composer prompt recall

This parity slice follows the pinned original's
`apps/web/src/components/chat/composerCommandKey.ts:136–212` and
`apps/web/src/components/chat/ChatComposer.tsx:2683–2693`: unmodified Up
at the first visual line and Down at the last visual line browse already
loaded, committed plain-text user prompts. Recall starts from an empty
composer, collapses consecutive identical prompts, and restores the empty
draft when moving past the newest entry. Navigation remains scoped to
the exact thread and unchanged recalled text; editing the draft ends
recall rather than replacing the edit. It does not send a prompt,
modify or roll back history, fetch older messages, restore context
attachments, or cross threads. This is a bounded keyboard interaction,
not full original composer or rollback parity. The Linux GPUI executable
built, and all 345 selected desktop tests passed, including the visual-edge
and bounded recall model tests. No graphical event replay was performed.

## Verified on December 7, 2026: first-attempt fixture Start claim

The first-attempt claim for an admitted process-bound fixture Start requires an
exact typed effect ID, command, thread, and run. It atomically advances only
a pristine pending row from attempt 0 to attempt 1, with no stale lease,
completion, or error metadata. A pending retry that has already consumed an
attempt is refused without changing its lease or claiming another row.
The lease alone is not proof of provider delivery: the caller must still
verify current ownership and, for wire continuation, the exact held session.
This does not enable restart resume, live providers, or any new route.
Disposable tests cover concurrent claiming, rollback on a wrong run, and a
previously attempted second Start that leaves the reopened database and
first-turn history unchanged without sending a second prompt.

The outbox has a separate reconciliation operation for an exclusive owner
after confirmed process loss. It cancels pending and running process-bound
Starts, including attempted Starts returned to Pending. Only running effects
of replay-safe kinds are requeued. This operation does not recover an ACP
session or prove whether a prompt was delivered.

On the wire preview, the adapter emits Running and acknowledges Start
locally before driving the ACP prompt. Neither observation confirms remote
acceptance. An exact durable terminal outcome can be read after reopening
without sending again; without one, the outcome may be unknown. Do not
treat a locally acknowledged Start as a reason to replay the prompt.

The isolated staged ACP wire composer distinguishes the local Start from
the peer's acknowledgement of the exact ACP v2 prompt request. The
authenticated Running status can expose that observation separately from
text, plan, and terminal settlement. The native composer displays it only
for the active preview and clears it when that run is no longer active.
The displayed observation is live-only and absent from committed history.
Separately, the staged actor can record the peer acknowledgement in its
own disposable SQLite store without a status poll. That receipt identifies
the exact attempt and owner; it does not write a reply or replay a prompt.
An absent receipt still leaves delivery unknown. This does not reconstruct
a provider session or enable recovery on production startup.

## Shared original-format history in the isolated generated composer

The optional `--enable-shared-project-history` modifier on the disposable
generated composer serves only the original bounded-history GET. It reads
the actor's Rust-written SQLite history, not the separate launch-check
fixtures. The original response is uncompressed. Native history exposes
completed replies, while the original projection can also contain the
already-committed user prompt of a running or stopped turn. Neither exposes a
generated reply before it commits.

The fixture writer stores user timeline items and assistant messages
separately. The original view derives a local assistant timeline row from
the matching completed run and stored assistant message. Its display item
ID and ordinal are not new durable timeline events or replay cursors.

This subset does not share catalog titles, open an existing user database,
serve original-client writes, start a WebSocket, or implement history
paging. It does not demonstrate normal browser bootstrap or full
original-client compatibility.

When updating this ledger, name the revision, exact workflow and environment,
and separate source inventory, bounded fixture checks, unchanged-client checks,
authorized real-provider runs, and paired visual/interaction reviews. A test
count is not a denominator for feature parity. See [parity gates](PARITY.md),
[provider acceptance](PROVIDER-PARITY.md), [original client startup](CLIENT-STARTUP-PARITY.md),
and [cutover roadmap](PORT-ROADMAP.md).
