# Rust rewrite progress

Feature and visual parity are not complete. The TypeScript/Electron code and
real T3 user state are not changed by these passes.

## GPUI visual updates

The welcome page, draft composer, sidebar, palette, panel tabs and transcript
activity controls now follow more of the web client’s sizing and interaction
patterns. The desktop uses additional Lucide assets from the web dependency.
See [UI acceptance](UI-PARITY.md) for manual checks and remaining visual work.
Settings still groups several Electron routes under broader native pages.

## Linux desktop and data import

The [Linux package](packaging/linux/README.md) starts the Rust server on
loopback and pairs the GPUI client. Named profiles separate local state and
pairing credentials. The [history importer](tools/IMPORT_STATE.md) copies
settled records from a compatible, offline SQLite database to a fresh profile.
Only synthetic databases have been exercised. Workspaces remain shared.

The project menu confirms archive and deletion, supports new folder creation
and saves a default checkout mode. When auto-pull is enabled, opening a project
checkout or refreshing Git status can fast-forward a clean default branch
behind its upstream. The check uses tracking refs already on disk.

The composer supports attachment-only sends, per-draft attachments and file
previews. Queued edits can remove existing files. The server keeps referenced
files and supports pinning a model on the same provider. The workspace file
viewer switches between Markdown source and rendered output. Raster previews
are bounded to one frame, 1 MiB and 16 megapixels.

## Queue steering and review previews

For a running turn with active steering support, the GPUI queue offers a
Steer action and the configured queue shortcut. The Rust server checks the
live binding before moving an ordinary same-model text prompt. It commits the
run, attempt, node, message, turn item and delivery request together. The
worker checks the captured turn again before delivery. If the captured turn already
completed or a live adapter explicitly declined, the server can restore the
unread prompt to its original queue slot. Stop requests, changed ownership
and ambiguous delivery errors prevent automatic retries. The native ACP
adapter does not advertise active steering.

Review previews now include per-file changes and counts for working trees,
branch ranges and commits. Metadata-only reads can defer patch generation.
Tracked-only reads skip untracked files. The desktop uses the returned counts
and flags partial previews. The server recomputes statistics on a subsequent
full request and does not yet cache by completion token.

## Desktop editing and queue management

The live client can edit workspace text files up to 128 KiB. It checks for
external changes before writing. This check and the write are separate
operations, so simultaneous edits can still race.

The transcript lists queued user prompts in server order. It excludes automatic
deliveries. Alt+Up in the composer opens the last queued message for editing
with the default bindings. Text edits preserve existing attachments. Slash
commands in queued edits remain unsupported.

The desktop suite passed 934 tests, including local client/server fixtures.
The focused queue and numstat suites passed 31 tests. Two Git status tests verified tracked changes and
staged lines before the first commit. The repository-wide
changed-file check found 11 TypeScript errors across the original server's
MCP toolkit, HTTP server and tests. Live provider and remote PR workflows
have not been exercised in this pass.

## Desktop navigation and search

The live GPUI shell uses a full-height project list and a separate settings
view. Project menus rename, pin and archive through `projects.mutate`. Restore
an archived project from Archive or reopen its folder. The thread toolbar
keeps Files, Changes and Terminal visible and groups other actions under More.
Time format is saved on the device and applied to transcript timestamps.

| Default shortcut | Desktop action                                          |
| ---------------- | ------------------------------------------------------- |
| Mod+B            | Hide or show the sidebar                                |
| Mod+N            | Start a thread in the active project                    |
| Mod+K            | Search commands, threads, projects and message snippets |
| Mod+Shift+F      | Search messages across threads                          |
| Mod+F            | Find within the selected thread                         |
| Mod+P            | Focus file search                                       |
| Mod+J            | Show or hide the terminal                               |
| Mod+D            | Toggle changes outside the terminal                     |
| Mod+Alt+B        | Hide or restore the panel without closing tabs          |
| Mod+Alt+E        | Expand or restore the panel                             |
| Mod+Shift+M      | Open or close the model picker                          |

Mod follows the platform. These actions use the configured keybinding rules.
Message search uses the Rust server's `orchestration.searchThreads` and
`orchestration.searchThread` methods. Find outlines the matching row.
Occurrences within one row share the outline. For a hit outside loaded
history, use Load older. The terminal and editor may consume key events
before they reach the shell.

The desktop and server build. The focused concurrent worktree retry check
passes with a server-assigned thread ID. A full test run and visual review
of these changes are pending.

## Desktop launch checkpoint

- In GPUI, **Add project** accepts a server path or a local folder. The
  composer targets the selected project and keeps failed drafts. First
  messages upload attachments before calling `orchestration.launchThread`.
- The Rust server launches in the project checkout, a registered existing
  checkout within workspace bounds, or a new managed single-repository
  worktree. New checkouts require `source-control:write`. Concurrent retries
  reuse the command receipt. Multi-repository provisioning and moving a
  reused thread into another checkout remain open. A remote start uses
  the local origin tracking ref without fetching.
- Linux GPUI smoke test with disposable state reached a visible user message
  in a new thread. The provider remained at Connecting. The host preflight
  reported `StandardMountReadOnly`. Stop has been tested with an injected
  ACP adapter. A real provider turn still needs a compatible host.
- Git creation and the SQLite commit are separate operations. Recovery of
  an orphaned checkout after an interrupted commit still needs coverage.

## Implementation history

- **Live orchestration dispatch:** `orchestration.dispatchCommand` is answered
  by the Rust engine on the services lane and commits events, receipts,
  projection rows and outbox effects to `statev2.sqlite` (schema at the
  original's migration 133). Every one of the original's 82 commands has a
  decider; the bullets below say what each slice covers. Thread lifecycle
  and metadata commands (create without an initial message, visit, mark
  unread, delete, archive, unarchive, settle, snooze, tool overrides,
  runtime and interaction mode, group, rename, branch, worktree, title
  regeneration, pin, tags, issue links, pull request link, unlink and
  watch, queued-run edits) work end to end, and a command that plans no
  events fails as in the original. A case that needs a seam this server
  lacks (chiefly a live provider runtime, cross-thread cascades and queue
  draining) is refused as not yet available and not recorded, so a retry
  works once the seam lands. An outbox worker, started by the first commit,
  runs terminal cleanup (with the thread's device sessions), preview,
  scheduled-task and attachment cleanup, delegated task stops and the
  deleted-thread purge (the original's tombstone). With no provider runtime
  hosted here, session detach, model selection and title updates settle at
  once; checkpoint capture, title generation and the provider turn effects
  wait for a runtime.
- **Route parity audit:** `tools/verify-route-parity.mjs` lists the original's
  routes and RPC methods against what the Rust server answers, and
  `tests/route_parity.rs` sends all 274 RPC methods through the router and
  fails when the answered set changes unexpectedly. Last count: 102 original
  HTTP routes (26 routed, 72 missing; chiefly auth admin, OAuth, guest,
  webhooks, voice, T3 Connect, preview, device hub and MCP) and 274 RPC
  methods (218 handled, 19 named as unported, 12 absent). `tools.agentMcpServers`
  is ported (`services/agent_mcp_servers.rs`).
- **Pull request poller:** `services/pull_request_poller.rs` ports the
  original's PR sync reactor (forge lookups, schedule, sibling URLs, watch and
  snapshot reads). `PullRequestSyncReactor::ensure_started` is not called at
  startup yet, and watch sync only reacts to "outdated" wakes.
- **Live shell and thread streams:** the services lane serves
  `orchestration.subscribeShell` and `subscribeThread` from the real
  `statev2.sqlite`. Each sends a snapshot from the projection tables, then
  live events read by cursor from the event log; the engine's commit
  broadcast only wakes the tails, which also poll every 500ms. Cursor resume
  mirrors the original (replay only the missing events, or fall back to a
  snapshot or `snapshot-required`), and thread live updates are coalesced as
  in the original. The descriptor advertises orchestration protocol 2. Shell
  opt-in trims, bounded thread paging and the wire projection remain open.
- **Live configuration.** On authenticated workspace connections,
  `server.getConfig` reads current settings, providers and shortcuts.
  `subscribeServerConfig` sends a snapshot and polls for changes. The GPUI
  client applies settings, provider lists and keybindings without reconnecting.
  Provider health deltas and discovery updates remain open.
- **ACP provider turns:** `orch_engine/acp_turn.rs` runs `provider-turn.start`
  for ACP instances that have an adapter registered. It writes the original's
  start records, sends the prompt over the Rust ACP adapter, ingests reply,
  provider turn and assistant item events, and settles the run completed or
  failed with the original's failure items; retries and the last-attempt
  `failStartingRun` follow the original. `checkpoint.capture` is enqueued but
  failed at once because no workspace runtime exists. Nothing registers an
  adapter in production, so real servers keep these effects pending. Non-ACP
  providers, restart recovery, runtime requests, checkpoint baseline and
  capture, and history injection remain open.
- **Stop during a registered ACP turn.** The server can interrupt a running
  root turn on its owning session. The adapter must confirm cancellation
  before the run is marked interrupted. The injected peer test covers the
  request, result, replay and reuse of the session. Delegated and background
  stops and a real external provider still need verification.
- **Real auth:** with `--workspace-services` the server persists pairing links
  and sessions in `statev2.sqlite`, signs tokens with a key under `secrets/`,
  stores pairing codes hashed, and prints a startup `pairingUrl`.
  `/api/auth/session`, `/browser-session`, `/pairing-token`, `/oauth/token`,
  the revoke routes and websocket tickets are live; cookie and bearer auth
  work on HTTP and `/ws`, and revoked or expired sessions drop their sockets.
  DPoP, T3 Connect devices, MCP approval, peer links and live
  `subscribeAuthAccess` are not ported.
- **First messages, queue draining and notifications:** server-origin
  `thread.create` with `initialMessage` creates the thread and starts its
  first run in one plan; client creates drop `initialMessage`, `linkOrigin`,
  `delegatedFrom` and `workflowRun` and force `createdBy: "user"`. Queue
  draining (`queue_drain.rs`, `startNextQueuedRunOnce`) runs before a send,
  after `queue.resume` and `queued-run.start`, and when an ACP run ends; a
  `checkpoint.capture` the server cannot run is failed as unavailable so the
  thread drains. `/goal` messages on Codex and Claude threads, notification
  `message.dispatch` and the pull request watch wake (including stale-wake
  cancellation and rewriting in the drain) are ported and pinned by captures.
  The pull request sync reactor starts with `--workspace-services`. Steering
  and the restart, manual and usage-limit continuations are not ported (they
  need the live provider-session registry), nor are delegated-task wakes.
- **Server gaps closed for the desktop client:** `projects.mutate` writes
  the orchestration projection, `orchestration.launchThread` is answered on
  the services lane (root workspaces only), `server.getConfig` reports ACP
  Registry providers and resolved keybindings, `server.refreshProviders` and
  `providerInstanceMutation` work, `subscribeAuthAccess` streams from the
  persisted sessions and pairing links, uploaded attachments are claimed by
  `message.dispatch`, and `/api/orchestration/threads/:id/history` serves
  real threads.
- **HTTP routes:** 51 of the original's 102 routes were answered before the
  last round; this round adds connect-device approve and revoke, webhook
  intake and delivery (rate windows, signature, filters, replay keys, prompt
  render, delivery log), unlinked T3 Connect answers, local dictation route
  guards, device-hub guards, the ten guest routes (shares stay inactive
  without a Connect hostname), the preview tunnel and GitHub pull request
  diffs. Cloud voice routes accept bearer sessions. Webhook runs fail as
  `dispatch_failed` until an engine-backed run host exists. MCP and its
  OAuth, the preview stream, `/ws/voice`, speech synthesis, OpenRouter
  sign-in and DPoP are not ported.
- **GPUI desktop client on the real server:** `--app` pairs with the startup
  pairing link, keeps a bearer per origin, follows `subscribeShell` and
  `subscribeThread`, and sends commands through `dispatchCommand`. Drawn
  surfaces (Home and Keybindings inspected on Linux with Mesa, matched
  visual comparisons still pending) include markdown
  transcript, work log, approvals and questions, diff panel, files panel,
  terminals, composer with model and mode pickers, `@` and slash menus,
  attachments, drafts, branch strip, command palette, keybindings, sidebar
  with sections, snooze, pinning and drag, settings pages, work screens,
  window frame memory and the menu bar. `UI-PARITY.md` lists what remains.
- **Sending a message:** `message.dispatch` is decided from projected state
  (`orch_engine/message_dispatch.rs`, the original's `dispatchOnce` case and
  `dispatchMessage`): the user message, starting on an idle thread with
  `provider-turn.start`, queueing behind an active run with held-queue
  release, title seeding, guest sends and the original's refusals. Intake
  forces user provenance, swaps in a guest's own files, checks attachment
  limits and per-project provider enablement. 18 cases match a capture from
  the original (`tools/capture-orch-message.mjs`). Steering, continuations,
  notifications, goal commands, provider switches, fork transfers, queue
  draining and `thread.create` with an initial message are not ported, and
  no provider runtime here runs the started turn yet.
- **Delegated tasks:** the eight `delegated_task.*` commands are decided by
  the engine (`orch_engine/delegate.rs`): remote task request, start,
  completion and owed stops, wake policy, and completion-delivery
  acknowledge and dispose, with the original's delivery planning and
  refusals; 32 plans and refusals match a capture from the original
  (`tools/capture-orch-delegate.mjs`). A local `delegated_task.request` is
  checked against its parent and then refused as not yet available, since
  it starts a turn in a child thread, as is any plan whose wake the
  original offers to the provider continuation service.
- **Prepared runs and runtime requests:** `prepared-run.progress`,
  `.release`, `.fail` and `.retry`, `runtime-request.respond`,
  `runtime-request.delivery.fail` and `provider-session.detach` are decided
  by the engine with the original's refusals and effects; 32 plans and
  refusals match a capture (`tools/capture-orch-prepared.mjs`). An accepted
  retry, a question answered by message, and an answer carrying files wait
  on the run-preparation, message and attachment seams.
- **Pull request sync and workspace commands:** link sync, watch sync,
  checks-reopen and branch pull request sync, auto-settle, adopt-folder and
  link-origin adoption are decided by the thread slice; 46 cases match a
  capture (`tools/capture-orch-pr-sync.mjs`). Nothing polls a forge yet.
  `thread.workspace.move` is ported up to its unfinished-work refusal; the
  checkpoint, project and disk checks after it, and a watch wake that sends
  a message, are not ported.
- **Card records and moves:** `thread.created.record`,
  `secret_request.record`, `feedback_request.record`,
  `handoff_request.record`, `link_request.record` and
  `thread.handoff.update` are decided with the original's refusals; 64
  cases match a capture (`tools/capture-orch-records.mjs`). A link answer
  that wakes the agent and clearing a pending move when a queued run could
  start are refused as not yet available.
- **Guest share commands:** `thread.guest-share.open`, `.redeem`, `.close`,
  `thread.guest-message.submit` and `.dismiss` are decided by the engine
  with the original's refusals, expiry, pending and resolved limits and the
  waiting-file byte limit; 26 plans and refusals match a capture from the
  original (`tools/capture-orch-guest.mjs`). Dismissing or dropping waiting
  files queues `attachment.cleanup`, which the outbox worker does not run
  yet. The guest link service (`guestShare.create`, `/api/guest/*`) needs
  T3 Connect and the signing key and is not ported.
- **Fork, merge-back and rollback:** `thread.fork` (side chats and forks
  from a run, joining or making a group) and `thread.merge_back` read the
  source thread under the original's locks and commit across both threads;
  twelve plans and refusals match a capture from the original
  (`tools/capture-orch-fork.mjs`). `checkpoint.rollback.fail` is ported.
  `checkpoint.rollback` refuses the cases decided before it asks the
  provider for its capabilities and is otherwise refused as not yet
  available, as is a file restore into a worktree.
- **Run control and queue commands:** `thread.stop`, `run.interrupt`
  (before the provider starts), `subagent.stop` (guards and app-owned
  tasks), `thread.interrupt.unresponsive`, `thread.background-work.settle`
  (no live sessions), `run.output.submit`, `thread.user-input.dismiss` and
  `queue.resume` with an empty queue are decided by the engine. Six of
  these plans match events and effects captured from the original
  orchestrator (`tools/capture-orch-run.mjs`). Anything that needs a live
  provider session, a child thread, delegated cohort disposal, the queue
  drain or delegated-completion delivery is refused as not yet available.
- **Cloud speech:** key saving, dictation for OpenAI, xAI, OpenRouter and
  ElevenLabs, the OpenRouter model catalog, read-aloud voice catalogs,
  single synthesis requests and the OpenRouter sign-in state are ported,
  with their HTTP routes on the workspace lane. Vendor requests go through
  `curl` with the key on standard input; a fixture checked against the
  original (`tools/verify-cloud-speech-wire.mjs`) pins requests and
  results. Streaming read-aloud, local voice models, the sign-in routes,
  secret-reference keys and NFC in custom-word uniqueness are not ported.
- **Provider selection:** `thread.model-selection.set` and `provider.switch`
  work end to end against a provider instance registry derived from server
  settings and the built-in defaults (order, enabled state and continuation
  identity match the original's registry). An unknown, unavailable,
  disabled or busy target is refused as in the original, with the same wire
  detail. A change that would have to reach a live provider session
  (planning a switch inside it, detaching it, or applying the selection to
  a running turn), and an instance that waits on a secret, is refused as
  not yet available.
- **Provider management methods:** the ACP Registry session, provider,
  logout, URL sign-in and managed-binary uninstall methods, and
  `provider.install.*`, `provider.auth.*` (except respond), ChatGPT
  reconnect, reset credit and feedback upload decode and scope-check as in
  the original. They answer every case the original decides before a live
  provider: missing projects and instances, install and sign-in refusals,
  no pending URL sign-in, feedback with no running session, and managed ACP
  binary uninstall. Anything that needs a live instance, agent, installer,
  OAuth or vendor API (including `prepareAcpRegistryAgent`,
  `updateProvider` and `mcpSignIn.*`) is still unsupported.
- **Native selected-thread Stop preview:** The real desktop launcher can
  stop the second synthetic ACP turn after its running text is visible,
  without removing the completed first reply. The separate natural
  two-turn launcher still completes both replies. The cloud check is
  headless and uses a fake peer; graphical use and live providers are
  not verified.
- **Persisted project snapshot foundation:** An unmounted projector reads
  the pinned project rows from an explicitly supplied read-only SQLite
  connection. It excludes deleted rows and does not scan folders, run
  scripts or Git, or add a route. Repository and favicon discovery remain
  out of scope.
- **Native sidebar width:** Ordinary project windows can keep resize
  preferences across launches when `T3_NATIVE_SIDEBAR_PREFERENCES_DIR` is
  set to an existing canonical private Unix directory (mode 0700).
  Double-click the separator to reset; shrinking the window does not
  overwrite the preference. Private previews do not use this setting.
  Graphical validation is pending.

- **Native project navigation and reading:** Large project sections start
  with a six-row preview and keep the selected thread visible; pinned and
  archived sections and full-order thread traversal stay independent.
  Quick Switch handles smart-quoted phrases and optional filler words.
  Find highlights counted occurrences in plain user rows with a distinct
  active result. Ordered Markdown list markers align while retaining their
  authored numbers. The read-only Git index groups literal paths by directory
  and shows conflict stages on one row per path, not working-tree status.
  In Files, opening a preview focuses it for keyboard scrolling; content
  and diff keep separate positions. Bulk expand skips ignored fixture folders.
  These are targeted ports, not a measured visual or interaction match.
- **One server build per test batch:** Headless Desktop RPC tests can use the
  absolute server binary built from the same candidate, passed through
  `T3_TEST_NATIVE_SERVER_BIN`. Without that override the tests ask Cargo
  to check or build the server once instead of trusting a possibly stale file.

- **ACP session-close transport:** A typed close request is available only
  for the currently bound session when the peer advertised support. Only
  a correlated success clears the binding. Failed or dropped exchanges
  cannot be retried on that transport. Verified with in-memory peers, not
  wired to the CLI, desktop, or a provider process.
- **Generated first-send delivery:** Before a prompt, one read-only snapshot
  checks the exact pending receipt and the current Start effect's owner and
  claim generation. It binds the command, project, app thread, run, root node,
  attempt, provider instance, provider thread, provider session, and driver.
  The snapshot does not reserve delivery or survive an await; relevant later
  calls recheck it. Initial process-free wire setup is separate from this gate.
  No default route or real provider is enabled.
- **Original chat request preflight:** The bounded original RPC envelope can
  be decoded and checked against server-held scopes and exact thread/message
  IDs. The pinned sign-out
  privilege check does not grant support for slash commands. First-send
  preview recovery also checks the exact project, thread and provider
  against the indexed row and its durable projection in one read snapshot.
  This does not admit real provider runs or add a public write route.
- **Native Quick Switch selection:** A keyboard highlight follows the exact
  project or thread ID across catalog refreshes rather than following its
  former slot. If that result disappears, Enter opens nothing until the user
  chooses another result or changes the query. Enter and clicks validate the
  visible result against the current loaded catalog, including filters.
- **Native Copy thread ID:** The project header can copy only the exact
  persisted selected thread UUID as plain text, including archived rows.
  Titles, project selections, drafts and stale callbacks cannot substitute
  for that UUID. This is the original's ID action, not its separate share
  link or rich thread-reference copy.
- **Native composer recovery:** A read-only **Check saved history** action
  keeps an unconfirmed send and its draft intact unless fresh completed
  history contains that exact command, text, and ACP options. It never
  starts another turn. A staged reload also invalidates old saved-draft
  replace controls; pending sends still allow selecting text to copy.
- **ACP draft and registry readiness:** The native draft list exposes a
  read-only Details view for the exact disabled local draft revision.
  Bundled registry unavailability is separate from a failed query, and
  bundled metadata is not labeled installed. A restart smoke checks redacted
  draft metadata; process-free wire tests cover exact ACP negotiation and
  refusal before opening a mismatched session. No live provider is added.
- **Native older-message paging:** The project reducer accepts only the
  adjacent older page for the issued cursor, without conflicting command IDs.
  Latest-page refresh retains already loaded rows only when the overlap is
  exact. The disposable restart smoke drives the same reducer with 19
  committed messages across three pages and a later read-only refresh.
- **Native synthetic chat reopen:** In the explicitly enabled ordinary
  synthetic mode, a settled Stop remains stopped after a Rust listener
  restart. An exact retry returns that receipt without starting a new turn;
  the stopped request and reply are not added to history. The headless native
  reopen check uses a fresh bootstrap lease and reads status and completed
  history without resending. `Stopping` remains provisional until settlement;
  recovery of an unresolved in-flight turn is not covered. Isolated wire
  runtimes and live providers are unchanged.
- **Bundled attachment cards:** An offline GPUI screen renders the sample
  image/file names, type and size labels, and the different unavailable
  states. Its standalone headless check exercises bundled metadata only;
  real attachment bytes, composer upload, and graphical parity remain open.
- **Find keyboard behavior:** Project transcript search only opens a result
  after explicit row focus and activation. In-thread Find disables occurrence
  navigation while older results are loading.
- **Generated project composer:** The normal native project client can opt in
  to an isolated Rust orchestration backend with two seeded threads. Send starts
  a generated turn; it either completes automatically or can be stopped. The
  existing history route reads completed turns from the same orchestration store.
  This preview permits two turns per thread, including stopped turns, and
  discards state on exit. It does not edit the catalog, open project files,
  or run real providers.
  Try the headless client with `bash tools/run_native_projects.sh --headless --generated-composer`.
- **Foundation:** Rust headless discovery and desktop readiness proof, persistent
  environment identity, and a GPUI preview of server connectivity. The preview
  is not an original screen.
- **Visual gate:** Fixed, tested screenshot comparison with per-capture scoring.
  No real original-vs-native capture pair has been scored.
- **Local browser auth:** Implemented the one-time loopback browser session
  exchange and a read-only session probe with strict Host/Origin checks and
  expiration. Does not port the original's full auth stack, expose remote
  access, or launch agents. Verified with 11 Rust tests, Clippy, and a live HTTP smoke test.
- **Authenticated RPC probe:** One-use local RPC tickets now gate a bounded
  WebSocket endpoint. The original `server.probe` response and JSON heartbeat
  work over a real connection.
  Verified with 13 Rust tests, Clippy, and the tracked live socket smoke test.
- **Initial configuration:** The Rust server returns a truthful read-only
  `server.getConfig` and begins the original `subscribeServerConfig` stream
  with its snapshot, accepts acknowledgements, and handles cancellation.
  The live snapshot decoded with the fork's actual TypeScript contract.
  There are no live provider/settings updates yet, and the existing full
  desktop/web/mobile clients have not been verified against Rust.
- **Synthetic thread stream:** An opt-in, authenticated `orchestration.subscribeThread`
  returns a fixed transcript snapshot, replays fixed synthetic turn items,
  returns an optional synchronization marker, and handles cancellation and an
  unknown thread. The fork's original TypeScript schema decoded the payloads
  from a live Rust WebSocket. No model runs, live transcript changes, or
  persistence are implemented in this slice.
- **Native test transcript:** The optional GPUI preview loads the synthetic
  transcript through the real loopback authentication and RPC transport.
  Its headless smoke command exercises the same client. This is a client/data
  check, not evidence of rendering or a visual score.
- **Shared screenshot seed:** The native client now uses the original desktop
  smoke test's “Release launch check” thread, with both user and assistant
  messages in the same order. The fixture export is reproducible and checked
  against the original database. The Rust runtime embeds the export as the seed
  and never opens the original SQLite database. The virtual display could not
  start in the current cloud environment, so there are still no paired captures.
- **Durable test transcript:** The opt-in server seeds a separate versioned
  SQLite database, loads it at startup without overwriting stored rows, and
  serves the existing authenticated snapshot/replay from that data. The native
  client reloaded a committed synthetic record after a real server restart.
  This does not migrate user data.
- **Test turn submission:** An explicitly writable fixture session accepts one
  original `message.dispatch` subset. The prompt, deterministic reply, and
  retry receipt commit in one SQLite transaction. The live check verified
  read-only denial, conflicting and identical retries, restart, and replay
  through the original schema. No real provider or full dispatch support.
- **Live test turns:** Open authenticated thread subscriptions get new
  committed records in order. The live check covers simultaneous sends, two
  subscribers, retry deduplication, acknowledgement backpressure and cancellation.
- **Native composer:** The GPUI test preview can send plain text and refresh
  the conversation. Sends reuse the authorized local session, and a failed
  send retains the draft for retry. The headless desktop transport is tested;
  rendering and keyboard/IME behavior on a real display are not verified.
- **Capture evidence:** A manifest validator checks matching capture settings,
  PNG hashes, the pinned baseline, and documented masks before scoring. The
  manifest tests use generated images, not app captures.
- **Native live subscription:** The desktop now consumes committed updates
  from the same authenticated WebSocket stream, resumes from its last cursor
  after transient disconnection, and deduplicates updates that overlap its
  own send refresh. A headless loopback diagnostic verified the transport.
- **Recent transcript projection:** The fixture implements read-only
  `orchestration.getThreadProjection` for the latest ten user turns. The
  original schema accepted the live response and unknown-thread error.
- **Provider startup diagnostic:** An explicitly invoked local probe reproduces
  the original Codex App Server startup handshake. It was verified with a
  mock subprocess; no actual provider installation, account or turn was tested.
- **Bounded fixture history:** The local SQLite fixture serves bounded
  snapshots with opaque cursors and older pages over the original authenticated
  HTTP routes. Only the synthetic conversation is in scope.
- **Mock Codex turn protocol:** The in-memory diagnostic covers one fixed turn
  from startup to streamed text and terminal completion. It does not run Codex,
  use an account, handle tools or connect the composer to a provider.
- **Graphical capture workflow:** The Linux capture guide and receipt utility
  pair matching application screenshots and validate their hashes, revision and
  fixture metadata before scoring. No actual app captures yet.
- **Native older history:** The preview starts with a bounded snapshot and
  offers earlier fixture rows on demand. Older rows and the live replay
  sequence are tracked separately; a fresh snapshot does not evict loaded rows.
- **Sidebar data:** The authenticated shell endpoint returns a read-only
  project and thread snapshot from the fixture, not real directories or users.
  Native navigation still needs to consume this data.
- **Dark chat styling:** The preview uses source-derived dark colors, a
  52px thread header, a centered transcript/composer and a distinct user bubble.
  This is a layout iteration, not a scored comparison or theme system.
- **Native fixture sidebar:** The native preview now loads its synthetic
  project and thread through the authenticated shell endpoint. It does not
  list real projects, open paths, or mutate project state.
- **Fixture shell stream:** The authenticated original shell subscription
  serves an initial snapshot and committed thread-summary changes. It
  coalesces summaries for slow subscribers, with no historical shell replay.
- **Mock cancellation:** The in-memory Codex diagnostic also verifies an
  explicit interruption and terminal notification for the matching turn.
  No live provider or tool execution.
- **First-class provider/UI acceptance:** The provider and UI ledgers reference
  pinned controls, states, drivers and ACP flows. The 95% representative visual
  check is separate from functional verification. No visual score yet.
- **ACP Registry settings foundation:** Rust recognizes the pinned registry and
  local-command settings with distribution and custom model metadata. Five
  shared cases compare Rust with the original TypeScript decoder. This is
  data-only: not discovery, installation, provider selection or live ACP.
- **Provider catalog and UI:** The native read-only provider preview reads
  original-compatible public metadata. Disabled Codex and ACP Registry example
  entries require an explicit disposable server opt-in; no runtime is installed.
- **ACP primitives:** Rust can rank and filter a supplied ACP Registry catalog
  and exchange bounded newline JSON-RPC initialization frames. Tests use
  pinned synthetic data; there is still no registry fetch or live agent session.
- **Transcript markup:** The native preview renders fenced code, headings and
  lists in assistant rows. Raw HTML, links and external content stay inert.
- **Git status foundation:** The Rust parser decodes bounded porcelain v2
  status records. The app does not run Git or expose a Git status route yet.
- **Native ACP Registry browse:** The opt-in Providers preview now searches a
  synthetic catalog on the authenticated original RPC. No network or install.
- **ACP session setup:** The Rust transport sends the original session/new
  request and validates the matching result on a controlled stream. No
  process launch, provider authentication, prompts or real conversations.
- **Git status projection:** Pinned wire output from explicit branch, remote
  and diff-stat facts plus parsed porcelain data. No application route or
  filesystem lookup exists for these operations yet.
- **Inline chat markup:** Adds a bounded subset of the reference's inline
  style and block quotes. No navigation, embedded media or HTML execution.
- **Keybinding data:** Rust resolves pinned defaults, valid overrides and
  diagnostics from bounded supplied configuration text. No shortcut actions or
  settings writes are connected to this parser.
- **Local ACP subprocess diagnostic:** An explicit trusted executable can
  receive initialize and session/new over pipes with isolated temporary
  paths, cleared inherited environment and bounded cleanup. Tested with a
  deterministic child, not a real provider account or model.
- **ACP setup draft:** The native Registry can advance to a draft review,
  and Rust has an inert ACP instance-create payload validator. Neither
  saves settings, installs, authenticates, nor exposes provider mutations.
- **Shortcut metadata:** Opt-in fixture config now exposes all 93 pinned
  defaults and respects the original stream omission option without file access.
- **Git ref listing:** Pure Rust ref/worktree selection, filtering and paging
  from supplied data, not a Git command or an app route.
- **Copy code:** Fenced assistant messages now offer an explicit native copy
  control. Literal payload tests passed; graphical clipboard and keyboard
  interaction remain unverified.
- **Local ACP setup review:** Providers can draft a local executable, ID, label
  and ordered literal arguments without resolving or running the command.
- **Disposable ACP draft storage:** The explicit `--test-acp-drafts` mode
  creates and lists disabled records through a same-origin, scoped fixture API.
  Storage is separate from settings and discarded when the server exits. The
  API does not enable providers or implement the original settings RPC.
- **ACP text stream:** Bounded ACP v1/v2 prompt framing and streamed message
  chunks pass on controlled streams. Not wired to a child process or composer;
  permission callbacks, interruption, resume, and real agents remain open.
- **Other slices:** Native assistant tables support limited Markdown syntax;
  Rust decodes a bounded subset of the original settings patch without writing
  settings, and projects per-file Git review metadata from supplied patches
  without running Git in the app.
- **Native ACP Save draft:** In the opt-in test scope, the native review step
  saves and lists disabled registry and local drafts over loopback. It retains
  the draft after a failure. Headless verification exercises the same typed
  transport and checks default denial, duplicate IDs and redacted list output.
- **ACP text over process pipes:** Linux tests exercise initialize, session/new,
  Unicode text chunks and completion against a deterministic ACP v1/v2 child.
  The public trusted-startup diagnostic still never sends a prompt.
- **ACP cancellation transport:** Explicit interruption sends a single ACP
  cancellation notification, accepts remaining text, and waits for the peer's
  actual terminal outcome. Controlled stream tests cover races and timeout;
  no live-provider interruption has been verified.
- **More parity groundwork:** Native transcript task markers and strikethrough
  are read-only. The original TypeScript client-settings scope and patch subset
  share test cases with Rust. A pure Git diff helper slices and bounds supplied
  PR patches; no API retrieval is connected.
- **Native ACP fixture chat:** The explicit ACP test mode connects the
  native composer to a deterministic in-memory ACP v2 peer through an
  authenticated loopback adapter. It shows partial text and supports Stop.
  In-progress state is transient. No provider executable or real credentials
  are involved.
- **More review UI groundwork:** Transcript dividers and simple Setext titles
  render as native blocks. The Git review tree projects file statuses and
  ordered directory changes from supplied paths, with no Git or forge calls.
- **Durable ACP fixture completion:** A successful prompt and reply commit
  atomically into the existing disposable transcript. The original snapshot
  and cursor replay recover the pair after server restart; identical retries
  reuse it, and the native view replaces rather than duplicates the preview
  once the saved item arrives. Cancelled partials and in-progress runs are not
  restored.
- **ACP session restore framing:** Capability-gated load/resume exchanges
  follow the pinned v1/v2 wire shapes. The bounded load slice retains only
  same-session text sent before the response. App wiring, message upserts,
  late replay and real provider validation remain open.
- **Composer editing:** The native input supports word movement, extension and
  deletion with platform modifiers and keeps IME composition intact.
- **Selectable ACP test profiles:** Native test chat can choose fresh v2,
  legacy v1 Load with fixed replay, or v2 Resume of a seeded session. Each
  uses the actual Rust protocol transport. Turn IDs are profile-bound so a
  retry cannot silently change providers or session setup. These profiles
  do not recover previous user sessions or launch provider executables.
- **Sidebar visibility:** Archived, subagent, side-chat and workflow-step
  entries are filtered from the native fixture sidebar. Ordinary forks stay.
- **Original client boot audit:** The pinned web resolver needs protocol-2
  discovery and a cookie-based upgrade. Mobile also needs its native OAuth
  authorization path. The [source audit](CLIENT-STARTUP-PARITY.md) identifies
  a read-only web startup test as the next acceptance gate; neither original
  client has been run successfully against Rust.
- **Read-only browser startup transport:** Explicitly enabled disposable
  fixtures advertise protocol 2 and accept the existing session cookie on a
  ticketless, exact-Origin WebSocket. Loopback tests verify login, initial
  config, shell replay and rejection of unsafe or writable paths, using
  the pinned TypeScript codecs. The unchanged web and mobile apps were not run.
- **Startup and native editing groundwork:** The welcome event and ACP
  option-update payload are validated data shapes, not wired actions. The
  native composer also supports line navigation and selection shortcuts.
- **Next:** Wire provider setup and selection to the original settings and
  configuration lifecycle, and verify more pinned client startup paths.
  Real provider sessions and paired visual captures remain open.

### Preview launcher and original client runtime

- Added [a one-command native preview](PREVIEW.md) using a disposable
  loopback sidecar and synthetic ACP. Headless uses the same native Rust chat
  client, not graphical rendering. No Electron, accounts, or real T3 data.
- The pinned TypeScript resolver and RPC session run unchanged against the
  read-only Rust startup fixture through a Node socket adapter and reach ready,
  config, probe, shell and lifecycle welcome on two successive connections.
  The original browser UI and mobile app have not run. Lifecycle sends typed
  fixture welcome only, scoped to the read-only browser fixture, with independent
  cancellation and no fabricated server-ready event.
- Deterministic ACP v1/v2 peers confirm a fixed negotiated config option before
  prompting. This proves the wire exchange, not a user-facing model picker or
  live registry/provider support.
- A synthetic read-only settings shape also matches the pinned schema in both
  directions. It is not an RPC and reads no user settings.

### Original web build and startup details

- Built the unchanged pinned `manpreets-code` browser bundle using its frozen
  lockfile with Node 26.13.1 and pnpm 12.14.0. This proves the sources build,
  not that they boot in a browser against Rust. The pinned Playwright Chromium
  download was unavailable (HTTP 403) on the validation host.
- The authenticated read-only browser fixture now accepts the original
  `server.getSettings({})` request, and its pinned TypeScript codec round-trips
  the fixed synthetic settings. Default and ticketed sockets, malformed
  payloads, and writes remain denied.
- In the native demo, synthetic ACP refusals, output limits and request limits
  have distinct friendly status messages and do not save failed partials.
  Simple Markdown web link labels render as inert text with no navigation.

### Selectable ACP preview and original thread loading

- The native preview offers two bounded fixture model choices on New, Load
  and Resume, exercising the actual negotiated ACP config update. A retry
  cannot silently change the model bound to its turn ID. The headless UI
  client exercises both choices across all three profiles and Stop, and HTTP
  smoke checks restart receipts. No live model is available.
- The unchanged TypeScript runtime now loads the seeded thread via original
  bounded HTTP and RPC clients, verifies exact message identities, and resumes
  from a partial cursor without a full duplicate snapshot. Only Node transport
  is verified; no web/mobile UI or historical multi-turn pagination claim.
- The launcher adds a read-only mode that cannot grant test chat or draft
  writes. Composer editing defers to marked IME input. The workspace file-tree
  projection covers supplied records, sorting and search but has no app route
  or live filesystem integration yet.

### Remove a temporary ACP draft

- Providers can confirm removal of one saved, disabled ACP draft. The local
  write scope and exact Origin gate remain mandatory. The isolated store
  removes one exact ID transactionally without changing another draft. This
  does not uninstall, configure, or contact a real ACP provider.
- The real HTTP smoke checks an unchanged peer draft, repeat 404, recreating
  an ID, malformed requests, forbidden origins, disabled/read-only modes,
  and cleanup. The headless native client exercises the same removal and
  refresh transport; only rendered dialog/input behavior remains unverified.

### Native Quick Switch

- The disposable desktop preview adds Ctrl/Cmd+K Quick Switch for the
  loaded sample thread and the Providers screen. The local query, result
  rank, keyboard selection and empty results are bounded and do not call
  an index or the server. Escape returns focus; confirmation and IME guards
  avoid consuming shortcuts in incompatible contexts.
- This is not original global search: no message body, filesystem, project
  enumeration, command catalog or user-defined shortcut support. Real
  keyboard/input on a graphical host and original visual comparison remain
  acceptance gates.

### Native Files panel

- A **Files** control in the sample chat opens the GPUI file tree. Expand
  nested folders, select a file, and inspect its relative path and status
  without leaving chat. Narrow layouts keep the draft while showing Files.
- The Rust client requests bounded read-only workspace metadata from the
  authenticated local fixture route. The corpus is fixed. No real workspace
  scan, arbitrary path or content access, Git action, or remote exposure.
  The CLI smoke exercises the native transport rather than a graphical
  window. Full file, diff and terminal workflows are not verified.

### Native file content and diff previews

- Selecting a file in the GPUI Files panel loads its sample text on the
  background worker and shows line numbers. The Content and Diff tabs
  distinguish loading, errors and unchanged files. A late response cannot
  overwrite the newly selected file or a reopened panel.
- The Rust server supplies only embedded content for exact sample paths.
  The same read session and loopback guard as the tree apply. The native
  client checks path agreement and bounds the response before display.
  The headless smoke reads the exact sample README, its unified diff and
  an unchanged nested file. No user filesystem access, Git operation,
  patch application or graphical capture is part of this slice.
- Next: wire real, constrained project selection and add the original
  per-file diff navigation; keep the opt-in preview isolated.

### Native ACP draft display names

- Providers can edit the display name of a disabled local or registry ACP
  draft. Leaving it blank restores the instance-ID fallback without changing
  provider identity, executable, arguments, credentials, or enabled state.
- A revision protects the exact draft against a competing edit or an ID
  deleted and recreated. The Rust transport enforces write scope and exact
  Origin. The UI reloads after a write rather than retrying it automatically.
- The native headless and real HTTP checks cover rename, clear, stale and
  missing drafts, and unchanged peers. This uses only the temporary
  scratch store; it is not a settings import or evidence of live ACP parity.

### Native Files search and local workspace boundary

- GPUI Files can filter loaded relative paths without a server search.
  Matching files retain their ancestor labels, normal folder expansion
  comes back when cleared, and keyboard selection will not open a stale
  hidden row. The fixture still does not scan the local filesystem.
- The internal Linux reader is tested with disposable manifests for
  explicitly approved relative source paths. Descriptor-bound reads
  reject links, hardlinks, special files, changed or oversized snapshots,
  and non-text. It has no startup option, HTTP/RPC route, or GPUI access.
  The next integration must enforce the [local workspace boundary](LOCAL-WORKSPACE.md).

- Committed transcript rows have a keyboard-accessible **Copy message**
  control. It copies the exact stored body as plain text, not UI labels or
  rendered markup. Incomplete turns are not copied and the app never reads
  the clipboard for this action. Original directive transforms and grouped
  row eligibility are not ported here.

### Read-only approved local workspace on Linux

- The separate native viewer can read text from an explicit manifest inside
  one operator-selected directory. GPUI keeps relative paths, local search
  and numbered content; the unavailable Diff tab is not shown. Files are
  not added by scanning and the original application state is not opened.
- The Rust server's distinct mode has only protected loopback tree and
  preview routes. Exact Host and Origin and a non-cookie secret are
  required. The operator supplies a manifest before startup, not through
  any route. Sanitized failures and bounds apply before displaying text.
- The launcher and native headless entry point are covered using generated
  local files in temporary directories. Graphical behavior, general project
  integration, original diff operations, and other platforms remain open.

### Native light and dark appearance

- Chat, composer, transcript markup, Files, Providers, ACP states, and
  the independent local workspace viewer use a shared semantic palette.
  Dark remains the default; light follows the original painted colors
  where supported. Focus and feedback colors adapt in both modes.
- Both preview launchers accept `--appearance=light|dark`. The native
  sidebar and local workspace header also switch the current session
  without reloading the project. No system-follow mode or persisted
  appearance setting is claimed.
- Palette and contrast tests plus headless option and launcher checks
  passed. Rendering, interaction and 95% per-capture similarity still
  require matched screenshots on a graphical host.

### Native find in the loaded thread

- Find searches committed messages already loaded in the GPUI conversation.
  The typed query matches case-insensitively and the count tracks
  occurrences, bounded with an explicit capped indicator. Previous/next
  wraps and an active result follows its message when earlier rows load.
- Ctrl/Cmd+F opens or refocuses Find, Enter and Shift+Enter navigate, and
  Escape returns focus. The active row is outlined and requested into
  view; streaming status does not intentionally move the view to the
  bottom while Find is open.
- The headless loopback check exercises the same matcher on the Rust
  server transcript. Original server-wide thread search, inline occurrence
  highlight, rich-content search and graphical interaction remain open.

### Include earlier messages in native Find

- When there is more stored test history, Find offers **Include older**.
  It loads the earlier pages through the authenticated Rust history route
  and searches them alongside the recent messages without changing the
  live resume sequence. The bar distinguishes loaded, loading, complete
  and retry states and preserves already-loaded results.
- Older history is read-only and bounded; a stale or incomplete batch
  cannot partially overwrite the visible transcript. Headless acceptance
  puts a unique match outside the initial page and checks both occurrences
  after loading older entries. No user database is touched.
- This covers all history of the disposable test thread, not the original's
  general search RPC, rich results, or database migration.

### Follow system appearance in GPUI

- Native session appearance offers explicit Dark, Light and System.
  System resolves the current light/dark value reported by GPUI and listens
  for platform appearance changes without reloading the window. Manual
  choices ignore platform updates; the default remains Dark.
- The two preview launchers accept `--appearance=system`. The app does
  not change system settings or save a preference across launches.
  Platform notifications, visible effects, and screenshot comparison
  require a graphical host and have not been verified here.

### Open approved Linux Files inside the native chat

- A Linux launcher opens two distinct loopback services: disposable chat
  and read-only approved Files. The GPUI chat chooses the approved-file
  client only on explicit opt-in; it never falls back to sample files in
  that mode. No file content or path goes into chat turns, or logs.
- The bounded manifest and separate bearer scope stay intact. In approved
  mode the pane has no synthetic Diff tab or repository discovery.
- Integrated headless verification exercises the two listeners and native
  clients with generated files, validates rejected configuration and reads,
  and checks cleanup. This does not prove graphical interaction or replace
  project management, version control, or real ACP integration.

### Native ACP draft accent color

- Registry and custom ACP draft identity now accept an optional six-digit
  hex accent color, with a live swatch and a keyboard-accessible clear
  control. Review shows the validated value; empty input omits the field.
- Tests cover both draft types, casing, clearing and invalid input. A
  disposable server smoke verifies the stored color stays intact when the
  draft label is edited or cleared, without exposing config in the list API.
- The draft stays disabled. The original full color picker, saved provider
  picker accents and live ACP execution are not implemented by this slice.

### Collapse the main native sidebar

- A persistent native chat header control and Ctrl/Cmd+B toggle the
  project and thread sidebar without resetting chat state. If a
  focused sidebar control would disappear, focus moves to the toggle.
- Keyboard tests cover the exact shortcut, modifiers, and key repeat.
  The toggle is per-window for this preview; restoring visibility across
  launches and graphical accessibility and focus checks remain open.

### Create and rename native projects and threads

- A standalone GPUI project browser can create and rename projects and
  nested threads in an app-owned Rust metadata store. Stable IDs keep
  duplicate titles separate. There are no synthetic records on launch.
- The Rust service runs in an explicit, separate private directory and
  requires a fresh authenticated loopback session. Mutations and retry
  receipts are transactional, with separate SQLite identity and schema.
- Use `bash tools/run_native_projects.sh` for temporary state. To keep it,
  provide `--state-dir /absolute/dedicated/private/directory` (an existing
  empty or native-projects directory accessible only to you).
- Server API create/rename/replay and restart are checked with disposable
  data. This slice has no chat, real workspace path, provider execution,
  archive/delete or original app data migration. Original project/thread
  RPC compatibility and matched native screenshots remain unverified.

### Archive and restore native metadata threads

- The native catalog separates active threads from per-project archived
  rows, ordered most-recently archived first. Archive/Restore is explicit
  and does not remove a title, parent, or thread. Archiving an open item
  returns selection to its project.
- The Rust metadata database migrates existing app-owned catalogs
  transactionally. Archive and restore use the same bounded retry receipt
  rules as create and rename. A read-only reload can dismiss an otherwise
  unconfirmed edit without sending it again.
- Bounded fixture tests exercise both directions, a wrong-state conflict,
  repeated commands, and persistence. Original running-session behavior,
  archive navigation/Undo, deletion, and graphical acceptance remain open.

### Persist synthetic ACP turns in native project threads

- Opt-in mode connects the selected native project thread to a built-in
  in-memory ACP test peer. It sends only literal text; no external model,
  provider credentials, project files, tools, or processes are used.
- The Rust catalog migrates its dedicated SQLite metadata store. It commits
  user and reply together only after a successful synthetic turn, scopes
  durable retries to the thread, and returns bounded history pages. Archive
  prevents new turns and preserves history. A turn cannot commit across an
  archive and restore cycle.
- Checks use two generated threads, repeated sends, older-page cursors,
  archive, and restart. Native headless transport reloads the persisted
  messages without printing them. This does not verify graphical behavior,
  production streaming or cancellation, real ACP, or the original RPC.

### Stream and stop in a native project thread preview

- In opt-in synthetic ACP mode, GPUI shows bounded intermediate reply
  text and a Stop action on the selected native thread. Stopping retains
  the composer draft. Intermediate output is never durable.
- Signed-in loopback runs are scoped to a session, thread and command
  ID. Stop wins before commit; after commit begins it cannot claim
  the reply was stopped. A completed reply is recovered from SQLite even
  after restarting. Settled Stop IDs also survive restart; unsettled runs
  are not recovered.
- Headless checks exercise real loopback incremental delivery, Stop without
  a stored partial turn, thread isolation and completed restart replay.
  This does not launch or test live ACP providers or verify GPUI pixels.

### Quick Switch in the native project catalog

- Ctrl/Cmd+K or the catalog Search control finds already-loaded projects
  and threads by title and project name. Selection opens the exact saved
  item, not a new draft. Duplicate thread titles show their project.
- Archived threads stay out of results unless explicitly included.
  Selecting one reads it without restoring it. Keyboard navigation
  has a bounded result list; dismissing the picker preserves the draft.
- Ranking and key handling are tested without a window. Original global
  content/actions search and graphical keyboard/focus checks remain open.

### Choose an ACP session path and model in native project chat

- The opt-in project composer selects Current New, Legacy Load or
  Current Resume and Alternate or Baseline for the next synthetic run.
  It actually negotiates those known values with the built-in ACP peer.
- The chosen pair is bound to the durable idempotency receipt and
  displayed in completed history when nondefault. Retrying a command with
  changed options is refused. A metadata migration preserves old rows and
  the default wire shape.
- Headless tests exercise current and legacy protocol generations,
  replay, restart, and mismatches. No live provider, installer, login,
  user credentials or graphical parity are verified by this slice.

### Format and copy completed native project messages

- Completed assistant replies use the shared bounded Markdown renderer.
  User text and in-flight output stay literal, and links remain inert.
- Completed user/reply text has separate keyboard- or click-activated Copy
  controls with exact-source payloads. Copy also works in archived threads;
  a draft or partial turn is never offered. Clipboard contents are not read.
- Unit coverage checks role and exact text selection. Native clipboard and
  rendered appearance still need graphical interaction checks.

### Find saved text in a native project thread

- Ctrl/Cmd+F searches the loaded committed user messages and replies
  as literal text, not live output or drafts. Enter/Shift+Enter and the
  Find controls move between matches, with active message highlighting.
- Loading an earlier page retains the same match when possible. Escape
  closes Find and restores focus. Only the selected native project thread
  is searched; this does not implement original server-wide search.
- Tests exercise matched roles and preservation after prepending a page.
  Key, scroll, and focus behavior still require graphical verification.

### Verify synthetic streaming through the headless Rust desktop client

- A diagnostic starts runs using the same native client methods as GPUI,
  observes intermediate output and confirms Stop without saving a partial
  exchange. A distinct Legacy Load/Baseline request completes and saves
  exactly once. The diagnostic prints no conversation data.
- Acceptance uses generated data and rejects nonempty catalogs before
  mutating them. Interaction, graphics, and live providers remain separate
  gates; this test is not a substitute for either.

### Explicit permission choices in native synthetic ACP chat

- The native project composer can explicitly send a Current New fixture
  turn that requests permission to display a generated message. A normal
  send never opts in. Allow once and Deny exercise distinct correlated ACP
  outcomes and never call a process, access a workspace, or run a real tool.
- The Rust loopback server accepts only the fixed in-memory permission
  request and a one-shot challenge bound to the signed-in session, thread,
  and command. A 3-second polling lease cannot outlast the 14-second prompt
  deadline. Expiry, Stop, stale clicks, and unrelated requests cannot grant
  permission. The default ACP transport still refuses unsolicited callbacks.
- Only a completed generated reply is stored in chat history, never the
  challenge or approval. A restart can recover that completed reply without
  recalling or re-running the approval. Expired or interrupted runs leave
  no partial turn. Reopening an uncommitted command after restart generates
  a fresh challenge, never a restored decision.
- Loopback acceptance exercises authorization, Allow once, Deny, expiry,
  Stop, and restart. The headless Rust desktop client also exercises both
  decisions. GPUI interaction/rendering and real ACP provider permissions
  remain unverified.

### Highlight matching text in native Quick Switch

- The picker styles the literal matching spans in thread and project
  titles and in the parent project label, without changing result order,
  selection, or archive visibility. Case-insensitive offsets map back
  to the original UTF-8 title, including lowercase expansions.
- Unit tests cover repeated and Unicode matches. Appearance still needs
  real visual acceptance against the pinned app.

### Exercise the public project launcher end to end

- Fixed the documented `--synthetic-chat` switch so the launcher
  forwards the explicit opt-in to the Rust server. A headless synthetic
  launch without a state directory runs the native user's generated
  streaming, Stop, and permission checks, then cleans up its scratch state.
  A headless launch against an explicit state directory remains read-only.

### Resize the docked GPUI Files pane

- In the fixed-thread native preview, the wide-window Files pane has a
  drag handle. Tab to the handle to use Left/Right in 16-point steps and
  Home/End for its bounds. The width preserves room for the chat and
  remembers the preference within the window.
- The compact Files overlay and approval manifest are unchanged. Resizing
  never reads or forwards a file. Pure tests cover geometry, key rules and
  drag offset; graphical pointer and keyboard checks remain open.

### Open approved Linux Files from the native project browser

- A separate read-only Files screen is now reachable from the native
  project catalog when explicitly enabled with a startup manifest.
  It supports tree navigation, search, reload and numbered text, with
  stale preview replies ignored after reload or close. It does not bind
  the approved directory to arbitrary catalog projects.
- Files live on a separate loopback listener behind their own bearer and
  never enter a project record, chat or provider request. With no approved
  manifest, no file listener or button is started. There is no sample
  fallback. The launcher tests use generated files and verify failure
  and cleanup without printing file names, bytes or credentials.
- The Files tree also has a keyboard-accessible Expand all / Collapse all
  control that operates on already-loaded folders and does not trigger a
  read. Collapsing a folder removes a preview if the file becomes hidden.
- Workspace assignment to an actual project remains a separate task.
  Cross-platform file confinement, original route compatibility and
  native visual/interaction acceptance remain open.

### Native project sidebar and Files breadcrumb navigation

- Ctrl/Cmd+B and the focusable sidebar control toggle the native project
  list. Hiding it does not select a different item or change saved data.
  The shortcut leaves Find, Quick Switch, Files and IME input alone.
- The Files preview draws keyboard-accessible parent breadcrumbs when
  search is clear. Activating a breadcrumb reveals that loaded folder
  and moves focus to the tree, without reading another file or changing
  the current preview. Hidden, stale or unapproved ancestors do not
  resolve or request bytes.
- Reload keeps valid folder expansion, query, cursor and selection. It
  clears previously displayed bytes before the request and reads only the
  exact still-visible approved selection again; errors never show old
  contents or substitute another file. The launch manifest is unchanged.
- Unit tests cover shortcuts, protected input contexts, bounded ancestor
  lookup and reload reconciliation. Native focus, scroll layout and
  screenshot comparison remain graphical acceptance items.

### Save disabled local ACP drafts from the native project browser

- An explicit `--acp-drafts` launch option adds a Providers screen for
  disabled local ACP configuration. The native UI reviews the command and
  arguments, lists saved drafts, and can rename or remove one with the
  current revision. The remove flow requires its own confirmation.
- The dedicated SQLite store in the private preview state is distinct
  from the original T3 settings and the old scratch ACP fixture. Command
  and arguments are stored as literal configuration and left out of
  receipts and lists. Registry, auth and environment fields are not
  accepted. There is no registration, activation or execution path.
- Tests exercise independent scope flags, local-only admission, durable
  save and restart, revision conflicts, private storage, and the Rust
  client's generated create, rename and removal path. Native graphical
  interaction, registry providers and actual ACP sign-in/runtime remain
  open acceptance gates.

### First real Git status read and native ACP reference browser

- The Rust server can run fixed Git commands against an app-created,
  disposable Linux repository. It reads actual staged, unstaged and untracked
  state with the existing Rust parser, bounds subprocess time/output, and
  cleans up the generated repository. It does not open a user repository.
  No worktree, live diff, forge, or source-control mutation is exposed.
- Native Providers can browse/search an offline ACP reference index from
  the pinned fork and inspect matching names, IDs and descriptions. The
  index does not represent live versions, registry availability, install
  packages or authenticated providers. It needs the existing draft scope and
  leaves saved drafts unchanged. The native Rust headless check exercises it.
- Native preview windows have explicit titles. The fixed sample user bubble
  caps its width at 80% of the transcript lane, matching the original width
  limit. Actual rendered appearance is not yet measured.

### Persist real catalog timestamps and restrict Files to one project

- Native project and thread creation, changes, archive and restore now
  persist actual UTC times with their metadata transaction for future
  shared orchestration. Migrated legacy records retain unknown dates where
  no time was recorded. Retry uses its existing receipt without changing
  timestamps. The existing native metadata response does not change.
- A Linux operator can bind a launch-approved Files manifest to one
  existing catalog UUID and its threads. Unknown project or thread IDs
  cannot trigger file reads. Opening another project does not expose the
  bound Files panel, including when two projects share a title. The
  association lasts only for the launch and never supplies context to chat.

### Reuse an ACP session across text turns; read real staged and unstaged patches

- Rust now owns a reusable, sequential, text-only ACP session above the
  existing transport. The ordinary synthetic chat path uses it. Tests send
  multiple prompts on the same negotiated v1 and v2 streams, distinguish
  a confirmed Stop from a terminal response that wins the race, and reject
  a reused v2 message ID or unsupported callback. An interrupted or
  malformed exchange can close the session; no uncertain stream is reused.
- The dedicated Rust catalog keeps an internal, opaque reference to an
  explicitly admitted session, scoped to one provider, thread and active
  generation. Archive/restore invalidates stale references. No installed
  provider, upstream ID, secret, path or authentication is stored or accessed
  by this internal API. It is not provider resume.
- Fixed Git commands now also produce actual staged and unstaged unified
  patches from generated Linux repositories, partitioned by stage with
  verified line counts. No user repository, alternate executable, revision
  argument, Git write UI or forge is exposed.

### Share one original RPC write with the native project catalog

- The opt-in original `orchestration.dispatchCommand` handler now accepts
  the title-only form of `thread.metadata.update` on a same-origin,
  single-use WebSocket ticket. It uses the same Rust store and receipt as a
  native title edit, so exact retry works across both paths and restart.
  Unsupported fields, including workspace, worktree, regeneration or
  continuation, fail closed instead of being silently dropped. Other
  original commands and client startup are not implied by this slice.
- The offline workspace-link command accepts an explicitly chosen existing
  project ID and canonical local directory. It records workspace identity
  without reading file contents, granting Files/Git access, or returning
  the absolute path through existing API snapshots. The native project
  view lets you copy the project ID. Rebinding a project or assigning an
  already-linked folder to a second project is not supported here.
- The Bitbucket Data Center merge response can be decoded into bounded,
  typed blockers for later PR UI integration. Conflict, approval and
  build gates are separate, while arbitrary host descriptions are
  redacted. This is not a live forge connection or merge operation.

### Show a linked project's actual Git index in GPUI

- On Linux, the opt-in **Git Index** view uses an existing explicit
  workspace link to read only `.git/index` via a confined file descriptor.
  Rust verifies the complete bounded SHA-1/v2 index and displays tracked
  relative paths, modes and conflict stages. The view does not run Git,
  open repository config or inspect any worktree file.
- The same-origin read route refuses sessions without access or projects
  without a link. The preview bounds its response and doesn't print
  workspace roots, object IDs or source content. The GUI reports unavailable,
  empty, error and truncated states separately.
- This is real tracked-file inventory for supported linked repositories,
  not status, source diff, editing, worktrees, or a networked forge. It
  also does not verify how the GPUI window looks on a native display.

### Read real linked projects in the original shell shape

- An opt-in private HTTP read emits actual saved project IDs, titles,
  workspace roots, UTC timestamps and catalog sequence in the pinned
  project-shell shape. It does not read those workspace files. The read
  is atomic and refuses to return a partial view when a row is unlinked,
  dates are unknown, or any active or archived thread needs projection.
- Exact origin, protocol and authentication gates are required to read
  absolute roots; the regular catalog API never discloses them. The
  generated test creates and links two real directories and checks
  restart, redacted refusal and the exact project-only response.
- Git Index now filters its already-loaded path labels locally. It
  preserves the same-project filter on refresh, distinguishes no matches
  from an empty index, and does not imply that truncated rows were searched.
- A bounded Jira workflow-status decoder preserves safe display names
  and maps only the exact `done` category to closed. It does not accept
  full Jira issues, reach a server or perform transitions.

### Keep native project appearance between launches

- An explicit Dark, Light or System choice in the GPUI project browser
  now persists in the private preview catalog. A launch flag can override
  that session without rewriting the saved choice, and a platform theme
  change while using System does not overwrite the preference.
- The same-origin Rust settings route only accepts the three exact enum
  values. Existing project rows, dates, roots, chat and sequence are
  unchanged, and no original settings or actual device theme are edited.
  The separate fixed demo remains session-only.

### Share native archive state, fence ACP restore, and compare approved bytes

- The original archive and restore commands now have an independent
  opt-in RPC lane for native catalogs without running chat. Both wire
  paths use the same thread record, archival timestamp and durable retry
  receipt. Strict frame validation and ticket authorization stay in place;
  unrelated execution and original orchestration commands are not enabled.
- ACP text sessions can restore over caller-owned streams. V1 load and V2
  resume are tied to the negotiated protocol. Replay remains separate
  from new prompt output, cancellation can stop before sending a restore,
  and a restored V2 message ID cannot reappear as new output. A launch
  contract models the missing isolation gates without starting a provider
  or treating this host as verified.
- A separate opt-in Files endpoint compares one approved text file's
  exact bytes with its regular Git index entry beneath the same pinned
  directory. The API returns only a small comparison result. It does not
  read other working files, start Git, apply filters or claim Git status.

### Show approved Git byte comparisons; save preview composer choices

- The native Approved Files view can explicitly compare a selected ready
  text file with its regular Git index entry. The comparison has its own
  opt-in, uses the separate Files bearer, reports a status only, and
  ignores stale responses after selection, reload or Close. No comparison
  runs on opening the viewer. The result is not Git status or a patch.
- The opt-in synthetic chat API can save its existing session path and
  model tuple per thread. The old defaults are unchanged, the save
  survives restart and archive/restore, and archived or busy threads
  reject writes. Nothing is sent to or configured on a live provider.
  These API preferences are separate from the current composer chooser
  until the native chooser is connected to them.

### Wire the durable native chooser and add explicit unsent draft storage

- The native synthetic composer now reads and saves its existing
  per-thread model/profile options. Only explicit chooser changes save
  them. Thread/attempt guards prevent old reads or writes from taking
  over a newly selected thread, failures have Retry, and active chat
  captures the exact options separately. No real provider is enabled.
- The Preview server now accepts explicit save/read/clear of unsent
  per-thread drafts. It uses an exact revision to prevent stale writes,
  preserves literal text across restart and archive/restore, and never
  sends or clears a message as a side effect of storage. The chooser
  above is live in native UI; draft storage is API-only in this slice.
- An exact offline workspace unlink can remove a saved association even
  after the linked folder is gone. It verifies project and stored path,
  does not open or delete files, and does not change project metadata
  sequence or chat history.

### Open and manage an explicitly saved native preview draft

- The native synthetic composer has explicit saved-draft controls scoped
  to the selected thread. They fetch only on request, record an exact
  revision when saving or removing, and do not auto-send. Loading into a
  nonempty composer requires a second explicit confirmation bound to the
  displayed draft and current text. Removing a saved draft does not
  mutate what is typed. Stale responses and conflicts are not retried
  silently.
- The linked Git index checks the held Linux directory identity against
  the explicit link before accessing the index. A different directory at
  the same path is refused; existing links from before identity recording
  can be explicitly verified again with the same link command. Paths
  remain metadata-only for other features. The read also rechecks current
  authorization before returning and bounds waiting without claiming
  cancellation of a blocking read.

### Search saved synthetic messages across preview threads

- **Search saved messages** performs a bounded literal search over completed,
  saved synthetic chat messages from the native project catalog. It excludes
  unsent drafts, in-flight replies, provider sessions and files. The request
  is explicit, and results can open the exact matching thread. Archived
  matches are opt-in. Search does not scroll to a message within a thread.
- Approved Files comparison now limits how long the client waits for the
  separate index-read operation. A blocking read continues holding its slot
  until it finishes; timeout does not make it safe to start another read.

### Read the linked repository's HEAD on explicit request

- The native Git Index pane can show a safe local branch label or
  **Detached HEAD** after clicking **Read HEAD**. This is a separate Linux
  launch opt-in; opening the pane or refreshing the index does not read HEAD.
  The server reads only the fixed HEAD file inside the held, verified linked
  root. No ref resolution, object ID display, worktree I/O, Git subprocess
  or status inference. Missing or unsafe metadata appears as unavailable.

### Pin and unpin native threads

- Explicit Pin and Unpin use a private native catalog projection checked against the
  current sequence, with shared durable command receipts. Pinned active threads
  appear first within their project. Archives preserve pins; restoring a
  thread restores its pinned placement. Stale or ambiguous results require
  a reload, not an automatic write retry. No drag reorder, original-client
  wire support, provider side effect or workspace operation is included.

### Native draft editing, registry filtering, and ACP option values

- The GPUI composer has bounded, local Undo and Redo with selection
  restoration. Provisional IME edits are grouped when committed; replacing
  a saved draft or clearing after a confirmed send resets editor history.
- The native bundled ACP browser filters after a short typing pause.
  Enter searches immediately, Clear goes back to browsing, and result
  descriptions have a collapsed summary and expandable details. No live
  registry request or provider setup is made.
- ACP option data can express an advertised empty select choice on V1 and
  V2, distinct from a literal `_t3/empty` choice. This does not wire live
  provider configuration into the native composer.
- The Linked Git HEAD smoke switches, renames and detaches branches in a
  generated repository. It verifies the endpoint leaves HEAD and catalog
  state alone and never returns the detached object's ID.

### Share pin writes and review disabled ACP setup

- Original `thread.pin` and `thread.unpin` now have a separate opt-in
  write lane restricted to non-chat catalogs. Native and original writes
  share SQLite state and the original receipt survives restart. No
  original thread read, pin event, reorder, or resume cursor is exposed.
- Local ACP draft creation adds a review before saving, with the exact
  executable and ordered literal arguments shown separately. Back keeps
  the edits, and the confirmation stores the reviewed values without
  installing, authenticating, enabling, or running a provider.
- The native project composer supports hard line breaks via Shift+Enter,
  multiline paste, and vertical keyboard navigation without changing
  single-line form controls. Generated loopback chat exercises multiline
  text through storage and restart. Soft wrapping and original graphical
  interaction parity are not claimed.
- The ACP text session retains its bounded setup and can explicitly set
  an advertised option over caller-owned streams. Option writes and prompts
  share an ordered request sequence. In-exchange configuration updates take
  precedence over a stale success snapshot, and the stream is closed after
  an uncertain result. This does not activate a provider, subscribe in the
  background, or wire live settings into the desktop.

Live provider, graphical interaction, and matched visual capture checks
are still open. The next wire step needs an atomic original thread
projection and real event cursors, not synthesized pin events.

### Navigate and edit native chats, reuse ACP option writes

- Previous/next thread shortcuts follow the native sidebar's active rows,
  including pinned threads, without wrapping or leaving a pending send.
  Both Quick Switch views now match unordered terms and quoted whole phrases.
- Project chat supports drag selection across visible rows, double-click
  token selection, and triple-click hard-line selection. Graphics and
  physical input remain unverified; no auto-scroll or soft wrap is included.
- Synthetic New, Load, and Resume runs now use the shared advertised ACP
  option writer. The generated peer sends a newer option notification before
  a deliberately stale reply, so the normal fixture checks precedence before
  prompting. The generated permission case remains separately fenced, and
  none of these paths launches a provider process.

### Refine native search, chat navigation, and ACP draft editing

- Quick Switch highlighting now follows the ranked match, including unordered
  terms and quoted phrases. It preserves the displayed spelling and Unicode
  boundaries when search normalizes case or whitespace.
- The multiline native composer adds whole-draft keyboard navigation and
  selection using platform shortcuts. Single-line forms, IME composition,
  and pending sends are not intercepted by these new shortcuts.
- The saved Preview transcript has a keyboard-accessible **Scroll to end**
  action outside Find. Refresh follows a new reply only near the end, rather
  than pulling a reader away from older messages. This is not the original's
  complete scrolling, follow, or position-restoration behavior.
- The disabled ACP draft form can remove any literal argument without
  reordering the others, including empty arguments. It moves focus to the
  adjacent field or Add button and still cannot launch a provider.

No graphical behavior or visual score is claimed for these changes.

### Reveal a saved message and refine composer and provider feedback

- Choosing **Show message** in saved Preview search opens the verified thread
  and targets the exact saved command, ordinal, and message role. A result
  that is not yet loaded can be located by explicitly loading older history.
  It does not start an automatic history scan or expose unsent drafts.
- The multiline composer recognizes Paste as Text and preserves clipboard
  tabs and normalized line breaks. Tabs display as a single space in this
  preview; tab-stop layout and soft wrapping are not implemented.
- Required executable and instance ID errors appear inline after a failed
  Review of a disabled ACP draft. The first invalid field gets focus and
  validation follows edits outside IME composition. No provider runs.
- Fenced transcript code can show a bounded literal filename or title
  using the original metadata forms. Titles remain inert, and Copy code
  still copies only the original code body.

These changes were checked headlessly and against disposable Preview state,
not with a display, matched visual captures, or a live provider.

### Advance shared thread metadata, ACP mode changes, and native Files

- The catalog can read one native thread's persisted project, title, dates,
  archive state and pin data atomically. Missing legacy dates remain unknown.
  This is an internal input to a future original-client projection, not a new
  RPC response: original provider/model/mode fields and transcript identities
  are not yet persisted, and the catalog sequence is not a stream cursor.
- A prepared ACP text session can explicitly select an advertised mode.
  It uses a mode configuration option when available, or the original
  V1 mode command when only advertised legacy modes are present. The
  exchange is bounded and never chooses a mode or option by guesswork.
- Bundled ACP Registry results support keyboard traversal between query
  and result actions without enabling an agent or contacting a registry.
- The read-only Files panel can copy the explicitly selected file's relative
  path using mouse or keyboard. The action never adds an absolute root,
  reads file content, copies stale selection, or sends anything to chat.

These changes do not verify live providers, the original client's full
thread display, the graphical clipboard interaction, or visual parity.

### Exercise Preview modes and persist explicit provider bindings

- Ordinary in-memory Preview runs now verify a fixed advertised nondefault
  mode before prompting, after the existing model selection. The current
  and legacy ACP handshakes use their own mode wire shapes. The separate
  permission demonstration is unchanged. This is not a user-selectable
  mode or a live provider.
- Private provider admission can atomically record the explicitly bound
  model, runtime mode, and interaction mode with its current session
  reference. A retry must match the exact admission; legacy rows retain
  unknown values. No wire projection or existing app state is imported.
- Native Preview chat keeps its saved profile and model behind a compact
  ACP options control. Opening moves focus to the selected profile; Escape
  in the options closes them and returns focus to the control.
- Native Files adds keyboard traversal of the loaded tree: Left/Right
  collapse or enter folders and Home/End move to loaded edges. The sample
  file's Content/Diff tabs retain a separate keyboard focus target.

The graphical interactions, original thread projection, live-provider
workflow, and measured desktop parity are not verified in this pass.

### Choose and retain a synthetic ACP mode per thread

- The native Preview ACP options can choose **Selected** (the previous
  default) or **Standard**. These are generated session modes, not runtime
  permissions or controls for installed providers.
- The Preview saves each thread's mode alongside its profile and model.
  Generated ACP confirms the chosen mode before prompting across current and
  legacy protocols. A completed turn keeps that choice in history, and
  retrying the same command with a different mode returns a conflict.
- The default mode is omitted from responses, preserving prior payloads.
  The permission demonstration remains available only in its existing
  Selected mode. No external provider, workspace access, or tool is enabled.

This is a synthetic loopback workflow, not a graphical acceptance check or
evidence of a live provider integration.

### Refine native chat browsing and prepare original thread reads

- GPUI chat drafts wrap at the available width without inserting or changing
  newlines. Vertical movement, line edges, mouse placement and IME bounds use
  the visual rows, with a five-row viewport. Single-line fields do not wrap.
  The wrapping and offset logic has headless coverage; bidirectional layout
  and real graphical interaction still need acceptance.
- The project sidebar can collapse individual project sections by mouse or
  keyboard without changing the open chat. Quick Switch, saved-message search,
  and next/previous thread navigation can reveal the selected thread again.
  The fold state is window-local, not imported from or saved to original T3.
- Native transcript blockquotes group adjacent marked lines and display the five
  standard GitHub alert markers as inert callouts. Copy still preserves the
  original source. Nested Markdown and exact visual styling are not ported.
- An opt-in ACP observer can read bounded inert plan notifications during a
  prompt: the V1 singleton, and V2 item, Markdown, file reference, and removal
  updates. Generated peers check the wire paths. No file reference is opened,
  and no existing transcript, UI, or live-provider capability is enabled.
- The native catalog (schema 15) can record explicitly supplied creation facts
  for a new dormant root and read them atomically when there is no Preview
  transcript or admitted provider history. Existing catalogs are not
  backfilled. Trusted provenance ingress and the original projection route
  still need to be wired; no catalog ordinal is an original stream cursor.

Next: wire only the authorized dormant-root subset to the original projection
schema and separately advance native provider setup and chat lifecycle. This
pass does not verify live providers, screenshot similarity, or performance.

### Show generated ACP Tasks during a native run

- **Send with Preview Tasks** explicitly starts an in-memory plan scenario
  on the selected synthetic thread. A separate Tasks panel shows the
  running step and completed count, and can expand the full checklist.
  It clears on Stop, completion or an invalidated attempt. Standard Send
  and the separate permission demo retain their existing behavior.
- The generated V1/V2 plan is carried only in the authenticated running
  status for its owner and command. It is not assistant text, not saved,
  not replayed, and cannot open links, run tools, or request permission.
- Disabled local ACP draft arguments can be moved up or down before exact
  review. Reordering keeps their literal values and does not start an agent.
- A test-only original projection encoder covers one explicitly admitted
  dormant root with server/system provenance, exact root facts, and no
  transcript or stream cursor. No route admits these roots yet.

Next: gate any dormant-root preview on its own loopback read-only fixture
and extend native ACP setup/lifecycle controls. Real providers, graphical
interactions, matched screenshot scores and speedup are not verified.

### Complete the isolated dormant read and improve native navigation

- An explicit disposable loopback server mode serves the original
  `orchestration.getThreadProjection` response for one generated dormant
  root. Fresh signed-in read scope, exact Origin and a one-use ticket are
  required. The mode accepts no existing state, logs no credential, and
  exposes no transcript stream, shell, provider, or write commands.
- Saved-message search results support keyboard navigation from the query,
  with exact-result focus, scroll and reveal. Composition and stale query
  results cannot trigger reveal.
- Approved Files can reveal an already loaded search selection in the tree
  without reading the file again. Registry Details can copy the exact
  bundled registry ID without treating it as installed or available.

The original-client check is deliberately limited to the generated read.
Next: implement revision-checked replacement of an existing disabled local
ACP command, with no readback of executable paths or arguments. Live providers,
graphical interactions, screenshot similarity and performance are not verified.

### Replace disabled ACP commands and reconcile interrupted chat

- Native Providers can replace the executable and literal arguments of an
  existing disabled local draft. The editor starts blank, then reviews the
  exact replacement. It never reads back the previous command, runs an
  executable, changes display metadata, or enables a provider.
- The write is fenced by the draft revision. Concurrent edits and reused
  draft IDs cannot overwrite newer data. An exact no-op retains its
  revision. Headless tests exercise real loopback replacement and storage.
- When a synthetic chat send could not be confirmed, **Check run status**
  reads the exact pending command without sending it again. Confirmed
  completion reconciles against saved history. Unconfirmed status keeps
  the draft and original request.

The development app still uses generated ACP for chat. No graphical parity,
performance, or live provider validation was performed.

### Persist the first ACP turn and replay it through completion

- A disposable Rust integration test plans and commits startup before calling
  a scripted adapter. It records the running turn, projects streamed text,
  and settles completion through the registered SQLite writers.
- After a database reopen the replay contains 13 ordered events. The attempt
  and root keep the original ACP null turn back-references; the provider-turn
  row itself proves ownership. Repeating completion is rejected without
  allocating IDs or appending events.
- Startup still uses a generated ready-session fixture. This does not wire the
  new workflow to desktop transport or exercise live ACP providers, real
  checkpoint capture, or graphical parity.

### Check durable start ownership across adapter delivery

- The scripted engine test now claims the start effect through SQLite before
  invoking its fake adapter. The first running event and its projection
  recheck the same durable claim generation in one write transaction.
  A stale generation writes neither an event nor a provider turn.
- A WAL reconnect test verifies bounded replay evidence against stored
  completion facts, then requires a snapshot for a fresh reader after pruning.
- The starting projection and prompt still originate from disposable test
  data. The engine path is not connected to native chat transport, a live
  provider, or a real checkpoint worker.

### Preserve navigation while reloading approved Files

- Reload in the standalone native Files view preserves the search, expanded
  folders and still-valid selection. It clears the old preview while loading,
  keeps keyboard focus on Reload, and ignores repeat activation and late
  replies from the previous load.
- The generated native project demo still passes streaming, Stop and history
  after a restart. The new engine fixture also binds the canned dispatch
  before adapter startup and checks the saved command receipt after reopening.
  These are headless checks, not a graphical comparison or a transport
  integration for the new engine.

### Fence startup planning with the durable start claim

- The scripted engine checks the exact claim generation in the transaction
  that plans and persists startup. A stale claim allocates no IDs, appends
  no events, and never reaches the adapter.
- The fixture checks again just before starting the fake turn and atomically
  with its first observation. This still does not enable live adapter calls.

### Run the scripted Rust engine from the command line

- `bash tools/run_scripted_engine.sh --offline` runs generated completion and
  Stop scenarios through the shared integration fixtures. Each scenario
  reopens its own disposable SQLite store to verify the outcome.
- The existing native launcher and production server do not use the example.
  The desktop still needs its own integration with the new engine.

### Restore keyboard focus when reopening the project sidebar

- Reopening the sidebar from its focused toggle returns keyboard focus to
  the selected project or thread. A collapsed project's disclosure is used
  when its selected thread is hidden. The global shortcut does not steal
  focus from the composer.

### Open the new engine's generated result in the native client

- The explicit native fixture launcher passes a bounded, versioned report
  from the Rust engine example to the Rust desktop over stdin. The reply is
  read back from SQLite and Stop comes from a separate verified scenario.
- The read-only view does not open a server, app state, or live provider.
  This is not yet native project Send/Stop on the new engine.

### Start the scripted engine from a persisted text command

- The generated first-send command commits its seven starting events, receipt,
  projections and one start effect atomically. Reusing the command with
  different content is refused. A second send into the occupied fixture
  leaves no receipt, event or effect.
- Assistant text now commits as provider facts rather than as the user's
  command receipt. The fixture reopens SQLite and verifies both the seven
  dispatch events and the subsequent 13 events. The v1 native demo still
  reports the post-dispatch count.
- The disposable root thread and ready fake session are still seeded. This
  has not been wired into native project Send or to a live provider.

### Trigger a scripted Send from the native preview

- The optional `--interactive` launcher opens an explicit Send sample view.
  It sends one bounded generated request over private pipes; the engine
  does not start a fixture or create SQLite state before that request.
- The headless mode exercises the same Rust request and result exchange
  without opening GPUI. Regular native project chat is unchanged, and the
  reported Stop remains a separate scripted check.

### Deliver a Stop request to the freshly started fixture turn

- The new Stop integration starts the canned turn through command intake and a
  leased adapter start, then sends Stop to that same fake session and turn.
- Stop saves its command receipt, interrupt-request item and effect atomically.
  Acknowledgement checks the exact lease generation. Reopening SQLite recovers
  the request and successful effect without treating replay as another Stop.
- The run is still running in this fixture: an adapter acknowledging the
  interrupt request is not a terminal observation. The preview has not gained
  a Stop button and no live provider was used.

### Record an explicit interruption observation

- After same-turn Stop delivery, the fixture separately supplies synthetic
  ACP interruption observations. The provider-turn event and its interrupted
  projection persist together, with the original attempt and nullable links
  left intact. Duplicate or cross-scope facts cannot amend that turn.
- The app run stays running at this stage. The validated terminal frame has
  not yet driven root settlement, checkpoint intent, or a desktop Stop state.
  A separate planner can prepare the linked interrupt-result item from an
  accepted Stop request and the observed interrupted turn; it writes nothing.

### Settle a scripted Stop only after its terminal observation

- A reusable ACP root interruption now commits the run, attempt and root
  as interrupted, the provider thread as idle, and the linked Stop result
  in one transaction. It records a pending checkpoint intent without running it.
- The same-turn test verifies that delivery acknowledgement alone does not
  change run status. A separate explicit terminal observation permits
  settlement, which survives reopening without redelivery.
- This is limited to the disposable scripted path; the native preview does
  not yet expose a Stop control, and no real provider or checkpoint runs.

### Wire Stop into the native scripted preview

- In the opt-in Stop preview, Send starts one fake turn through the new
  Rust engine. Stop becomes available only after the server reports
  Running. The view shows Interrupted only after same-turn settlement
  and SQLite reopen are verified.
- The separate completed-reply preview and normal native project chat
  are unchanged. The new session uses two bounded frames on private
  pipes; it does not start a network service or contact a live provider.

### Read the first Rust turn's durable outcome

- An internal read now binds the exact original first Send to its stored
  receipt and run in one SQLite snapshot. It distinguishes pending intake,
  settled interruption and a completed plain reply after restart. Changed
  requests or inconsistent records are refused; streamed fragments and
  interrupted text are not returned as a completed reply.
- This is a read building block for the native project composer. It neither
  registers a route nor writes a second copy into the legacy catalog. The
  normal composer, repeated sends and live ACP still need integration.

### Claim the exact Rust start effect

- The scripted runner claims only the start effect for its own command and
  thread. The atomic SQLite claim keeps normal same-thread queue order
  and cannot take an unrelated queued effect. It leaves malformed or
  unavailable candidates unchanged and still requires the normal
  pre-delivery checks before starting a turn.

### Admit generated project turns into a shared Rust preview store

- Multiple generated threads can share one private temporary SQLite store.
  The new backend accepts the exact first Send with bounded composer text.
  Reusing a client command ID in another thread keeps receipts and Start
  effects separate. A changed retry or a second distinct Send on the same
  thread is refused instead of overwriting history.
- It reads the first command back from the same SQLite store without a
  separate history copy. This is a backend building block: no project routes
  or real providers use it yet, and reopening the private database does not
  make a new server process resume the preview.
- A scoped claim can also prepare the exact generated run through the
  existing startup writer. This records five startup events without any
  provider call and still reports Pending until terminal settlement.

### Finish or stop the generated project turn in the Rust backend

- The shared preview store now starts the exact queued turn on the
  in-process fake adapter. It checks the persisted lease before opening
  and again before delivery, then records a separate running observation.
- One generated thread can settle its fixed reply while another stops its
  own running turn in the same store. Stop uses an exact interrupt claim,
  and acknowledgement alone never produces an Interrupted result.
- Both terminal outcomes are read back after reopening the same SQLite
  files. These are generated engine tests, not the normal project composer,
  live ACP, or reopening a new server process. No checkpoint is executed.

### Choose completion or Stop after the generated turn starts

- The generated project adapter now emits only Running at Start. The same
  session can later deliver its exact terminal frames or accept Stop; it
  cannot do both. Checkpoint execution and live providers remain off.
- A bounded composer worker owns the private store and live handles for
  its configured generated threads. It resolves competing actions in
  order and reports persisted outcomes, not the caller's requested action.
  This worker is not registered with the normal project HTTP or GPUI path.
- An explicit timed worker option completes a generated turn two seconds
  after Running unless Stop settles it first. Retrying Send does not extend
  the deadline, and reading status does not trigger completion.
