# Critical path to the native port

Compare against the pinned `manpreets-code` at
`02d727552763da9f5440b9c96271f8152dae2454`. The [parity gates](PARITY.md)
still define done. Neither line counts, commit counts, a weighted review
estimate, nor passing fixture tests measure the completed port.

Start several independent tracks, but make integration milestones about
workflows running together, not the number of components added.

| Track | Next acceptance gate | Parallel work that does not depend on it |
| --- | --- | --- |
| Real provider turn | Under an explicitly authorized disposable setup, connect the native composer to one real provider using the same Rust thread service as the original contract. Observe streamed output, an explicit permission request, Stop, and durable restart/replay. Keep unsupported actions disabled. | Exact wire codec and state tests, explicit provider controls, process isolation design. Do not treat the generated ACP peer or a handshake as the real turn. |
| Shared orchestration | A project/thread created in the native UI appears in the unchanged client's original-contract projection using the same records; names, ordering, mode, timestamps and ownership are real, not invented. Then port edits, deltas, history, checkpoints and reversible migration with generated copies. | Capture exact original contracts and add real persisted metadata. Keep the preview routes distinct until the shared behavior is verified. |
| Git and worktrees | Real read-only status and focused diffs from a separately approved disposable repository, then controlled worktree mutation with correct recovery. After that, verify normal source-control and fork-specific Bitbucket Data Center PR/merge-check workflows against a test service. | Grow the real Git command boundary with bounded output/lifecycle, reuse tested parsers, and keep RUST-GIT-02 reserved. A generated repository probe is not workspace integration. |
| Native shell and screens | Connect GPUI controls to those actual workflows. Compare each matched view/state with the pinned app on a graphical host; every representative capture must reach 0.95 and pass an interaction review. | Native focus/navigation, missing screens and an early macOS build/launch on a supported host. Reuse the [provider](PROVIDER-PARITY.md) and [UI](UI-PARITY.md) ledgers before marking a row complete. |
| Full deployment and cutover | Electron and the TypeScript server are no longer required for the native product, the unchanged web/mobile clients work against Rust, and platform installers/update paths and release benchmarks are verified. | Independent tracks for terminal/preview/attachments, settings, Jira/Linear, MCP/workflows, remote auth/pairing, distribution and the fork-specific trust/usage controls. Do not expose the preview beyond loopback. |

The real provider and shared data model are the critical path. Front-load
them over additional demo polish, while independent workspace, Git and
platform work proceeds. [Progress](PROGRESS.md) records verified slices
and their limitations, not completion scores.

## Next real-provider gate

The current disposable ACP contract deliberately denies all network
egress. A worker with isolation utilities installed is not sufficient:
the current cloud development host does not expose delegated cgroup-v2
controls for observing and tearing down a whole provider process tree.
Keep real providers disabled here.

The next acceptance run belongs on a designated disposable Linux host.
First verify the sandbox with a generated canary and independently observe
whole-tree resource limits and cleanup, the separate `/work` view, and
denied access to host services. Only then, with separate authorization,
run the verified native workflow against one named provider. An offline
provider can use the no-egress contract. A cloud-backed provider needs a
separate explicit credential and egress policy; do not relax the existing
disposable contract to make a cloud login work.

The first Linux supervisor primitives stage bounded, SHA-256-verified
bytes in a kernel-sealed, non-executable descriptor and decode cgroup-v2
accounting for aggregate CPU, process count, memory, and population. The
sealed descriptor is not a loadable runtime or permission to execute; the
counter snapshots do not prove which cgroup produced them or that limits
and cleanup were enforced. Next bind both to one trusted supervisor
instance and independently verify its generated-only canary on a suitable
host. No provider mode is enabled by these prerequisites.

The passive Linux host check is available with
`cargo run -p t3-native-server --example acp_host_preflight`.
A candidate result is a prerequisite only. It does not validate the mount,
process, storage, network, or cleanup isolation of a provider run.

Use a disposable Linux VM or runner for the next gate, not an existing
project machine. The trusted supervisor needs an empty delegated cgroup-v2
domain with CPU, memory, and PID controls available and the supervisor itself
outside the test leaf. A generated canary must enroll atomically, verify
configured memory and PID limits, account for cumulative CPU separately from
CPU rate, and verify whole-tree teardown. This still does not qualify provider
egress, runtime closure, the workspace mount, or credential handling. A
descriptor-bound helper now prepares an empty generated leaf and reads back
the memory and PID values; the VM canary still needs an independently tested
atomic enrollment and cleanup lifecycle.

The bound ACP first-turn path now has an isolated application adapter:
a private scratch project and thread, one already-bound peer, scoped Send
and Stop, and receipt-backed status and history. Its separately constructed
loopback router is not registered by the normal server or advertised by
its descriptor. An explicit Linux launch can inject the private capability
into the existing GPUI composer. The window reads its single project and
thread directly from the private server's authoritative scratch catalog,
without another server, extra catalog writes, or legacy tools. The scratch
host removes its private state at teardown: this is not normal workspace
integration or product restart recovery. An unconfirmed send is shown
without authorizing replay, and a provisional prefix is never stored as a
completed reply.

The headless local-session example runs the same private router over
loopback with an in-memory ACP peer. It needs no provider binary, real
account, user checkout, or external connection.

A separate private opt-in exposes the original project snapshot for that
owned scratch project only. Bound ACP completion also records its final
assistant turn item atomically with the message, and the original-format
history reader can recover one verified completed local pair. Its original
HTTP path is visible only with the same explicit opt-in. It requires a valid
cursor tied to the exact completed local timeline, never advertises a cursor
or fills in an unsupported history, and does not claim default, Stop, or
older-page compatibility. The completed private thread can also be read
through the original bounded snapshot path, with real server provenance
and the peer-confirmed model. A synthetic loopback run verified all three
reads with the pinned original schemas; this is not a verified unchanged
client launch, a general catalog, or a live provider session.

The local example also offers an explicit retained read-only check. The
owned supervisor can hold this scratch artifact after a clean terminal
shutdown, then reopen the completed snapshot without a provider. Ordinary
scratch launches still remove their state, and this check is not a
cross-process, crash-recovery, or existing workspace test. An explicit
Linux demo can pass the same retired artifact to a separate native read-only
window via anonymous stdin and a dedicated authenticated localhost read.
The closed ACP owner is not resumed and the viewer cannot write. This is
not normal catalog reopen or evidence that a window rendered in CI.

The second-turn intake can stage one additional Send on the same
nonretained bound peer after proving the first turn completed. It keeps the
real app directory, advances the persisted ordinals, and disposes of only
the exact untouched scratch checkpoint in the same write. Rollback leaves
no second receipt or partial checkpoint change. This stage does not
dispatch the second prompt or expose a second Send route.

The owned second Start can now be claimed exactly once and prepared in
SQLite using the actual acquired ACP model and native session. A separate
delivery check yields the second prompt on the same borrowed transport.
The test checks preparation and replay refusal; it does not send a second
provider frame or claim a second completed reply.

The next engine-level proof sends both prompts on one injected ACP
transport with one initialization and one session creation. Both replies
and all four authored items commit, and repeating settlement is refused.
That proof does not turn on a two-Send HTTP/GPUI mode, Stop for the second
turn, or multi-turn retained recovery.

The private composer can also opt in to a second Send. The same owned peer
handles both prompts, with the second unlocked only after the first reply
settles naturally. Both replies are readable after completion. Replay, a
third Send, Stop for the second turn, and two-turn retained recovery stay
disabled. This wiring does not change the default routes, use a live
provider, or verify a rendered desktop window.

Two independent navigation slices have limited scope. The isolated Find
socket can read the actual stored text from one explicitly bound, cleanly
retired scratch ACP thread, using the original search request and result
shapes. It does not use fixture rows, accept regular workspace sessions,
or display tool and skill renderings. Native Settings → Maintenance can
read a database storage sample from an authorized workspace-service RPC
and show the original compaction recommendation threshold. It does not
execute maintenance or claim full settings or visual parity.

In the editable native catalog, Quick Switch can pick the exact project
for a new thread and open the normal title editor. Picking and canceling
do not write; saving uses the existing metadata transaction. The explicit
original title-compatibility listener can also read titles and link
metadata from the same persisted catalog for selected IDs, including
archived threads. Neither path grants workspace or provider access. In
the private editable catalog, a pinned thread can move one step up or
down among active pinned threads in its project. The move checks the last
observed catalog sequence and displays only the confirmed saved order.
It does not change pin timestamps, archived pins, or another project.

Before an existing selection can acquire an ACP owner, the isolated
catalog can now prove which active project and thread were selected,
including their persisted lifecycle generation. A private Rust transaction
can project the original plain thread creation for that exact identity in
the separate orchestration store and write its receipt atomically. The
trusted supervisor can explicitly pass that exact selection to the private
single-turn composer. The writer requires the original creation event to
remain first. In a loopback test, the held synthetic peer got exactly one
prompt and native status/history returned the actual completed pair for
the chosen IDs. The private catalog does not show sibling records. This does not
make both databases atomic, adopt an existing workspace, start a real
provider, or enable a second selected Send or the original bounded
history route. The supervisor may now prepare the exact disposable scope
and working directory before connecting a peer. Activation consumes one
matching in-process witness; crossed preparations fail before any ACP
handshake. This witness is not process-isolation proof. The inert
readiness contract binds any eventual plan to that exact prepared scope
and keeps the local recorded cwd separate from the peer-private
`/work`. Current synthetic transport behavior is unchanged; there is
still no independently verified production host or stream authority. The explicit
selected-retained supervisor path can reopen one naturally completed
pair after the exact peer and both writers are gone. Its native-only artifact rechecks the same catalog selection,
immutable creation receipt, and real stored message IDs in a fresh
read-only snapshot. The ordinary retained viewer and original routes do
not accept this artifact. There is no cross-supervisor recovery.

The ACP text runner does not launch or sandbox a process. Confirmed ACP
cancellation is not proof of process-tree containment. Before a live test,
provision a disposable provider account/service and an isolated execution
host with no user secrets/workspace mounts, enforce the text-only and
process limits outside the provider, and verify bounded cleanup. The
generated transport and existing startup handshake do not satisfy that gate.
