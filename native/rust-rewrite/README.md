# T3 Code Rust rewrite

Experimental native desktop and headless server rooted at the fork's `manpreets-code` commit `02d727552763da9f5440b9c96271f8152dae2454`. The current slice is **environment discovery, desktop readiness, a local browser session, and a synthetic chat flow with authenticated RPC**, not a replacement for the original app. The original desktop, server, web, and mobile sources are unchanged.

For a parallel contribution, start from [the task ledger](TASKS.md) and
use the assigned file boundary and handoff rules. The
[native port roadmap](PORT-ROADMAP.md) defines the critical integration gates.

## Run

For the one-command disposable desktop demo (with synthetic ACP), see
[Run the native preview](PREVIEW.md).

From this directory, in one terminal:

```sh
cargo run --locked -p t3-native-server -- --state-dir ./.t3-native-state
```

The server refuses non-loopback binds. This prototype has no remote authentication and must not be forwarded through a proxy, Cloudflare Tunnel, or a LAN-facing bind. Use a new state directory, never your real T3 state directory. It creates an independent environment identity and does not open the original T3 database or provider credentials.

```sh
curl --fail http://127.0.0.1:43831/.well-known/t3/environment
cargo run --locked --manifest-path desktop/Cargo.toml
```

The GPUI window reads the actual server descriptor and shows the connection state, platform and version. Its independent Cargo lockfile keeps GUI dependencies out of the server build. On Linux GPUI requires system graphics/font development libraries and a graphical session. No Electron or Node is needed for these two Rust binaries. The server remains usable on a headless system.

## Try one selected native chat thread

On a Linux x86-64 or aarch64 graphical session, build the desktop and pass the
absolute canonical path to your trusted build:

```sh
cargo build --locked --manifest-path desktop/Cargo.toml
cargo run --locked -p t3-native-server --example selected_bound_acp_desktop -- \
  "$(realpath desktop/target/debug/t3-native-desktop)"
```

Open **Selected demo thread**, enter one plain-text prompt, and send it.
The peer starts a canned reply and completes it after about four seconds.
You can press Stop before then. Closing the window tears down the disposable
project, session and localhost server. No real provider or workspace is used.

To reopen that same selected conversation, run this demo with `--reopen`
before the desktop path. Let the canned reply finish, then close the first
window. The supervisor retires the live session and opens a second, read-only
window for the same saved prompt and reply. An unsent, stopped, or incomplete
turn will not open a second window. Both windows are part of the same
disposable supervisor run.

### Try Stop on the second turn

On the same Linux graphical session, use the separate two-turn demo:

```sh
cargo run --locked -p t3-native-server --example two_slot_stoppable_bound_acp_desktop -- \
  "$(realpath desktop/target/debug/t3-native-desktop)"
```

Send one prompt and wait for the canned reply. Send a second and click
**Stop**. The first reply remains visible; the stopped turn doesn't add a
finished reply. The demo never sends a third prompt. It uses a disposable
local thread and an in-memory ACP peer, not a real provider or user workspace.
The standard launch and the one-turn demo are unchanged.

To check the same Rust desktop client without opening a window, add
`--headless` before the desktop executable path. The check sends two fixed
prompts, stops the second, and confirms the first saved reply is unchanged.

### Check chat on a thread created through the original event protocol

Use the compiled native desktop without displaying a window:

```sh
cargo run --locked -p t3-native-server --example two_slot_stoppable_bound_acp_desktop -- \
  --headless-original-thread-history "$(realpath desktop/target/debug/t3-native-desktop)"
cargo run --locked -p t3-native-server --example two_slot_stoppable_bound_acp_desktop -- \
  --headless-original-thread-stop "$(realpath desktop/target/debug/t3-native-desktop)"
```

For both completed Sends on one held peer, give the same command
`--headless-original-thread-two`. To open this generated original thread in a
native window on Linux instead, give it `--original-thread`. Type two test
messages, waiting for the first canned reply to finish before the second
Send. You can stop either turn. Stopping the second keeps the first reply
visible. The explicit headless check for that case is
`--headless-original-thread-stop-two`. Closing the window tears down the
session and deletes the disposable data.

To choose a title before opening a fresh generated thread, pass
`--new-thread "A new native preview thread"` before the executable path rather
than `--original-thread`. The launcher accepts a plain title only; it creates
the temporary project and thread itself. The corresponding
`--headless-new-thread` check verifies the authored title in the native
catalog and sends one test message on that exact thread.

On Linux, `--pick-new-thread` before the executable path opens a native
title chooser instead of taking a title on the command line. Cancelling does
not start the preview. Confirming creates the disposable original thread and
opens its composer.

To use a second native window for the saved reply on Linux, run the same
example with `--original-thread-reopen`. Send one test message, wait for its
reply, then close the live window. The supervisor verifies a read-only reopen
of the same generated SQLite file and opens the saved reply in a separate
read-only window. A cancelled or unsent message does not open the viewer.
No provider is restarted, and the disposable chat is not retained after the
supervisor exits.

The history check sends one message, verifies the completed reply, shuts down
the generated session and its writer, then reads the same database with a new
read-only connection. The Stop check waits for a live reply preview and verifies
one cancellation on the same test peer. Each run uses fresh disposable data.
These checks do not display a window, persist data across runs, or exercise a
real provider. The headless history check also reads the sealed reply through
a separate native read-only client.

### Open the read-only native project sidebar

On Linux with the same desktop build, run:

```sh
cargo run --locked -p t3-native-server --example event_shell_sidebar -- \
  "$(realpath desktop/target/debug/t3-native-desktop)"
```

The window reads the same Rust event-backed shell used by the original
protocol. It opens a fresh disposable project and only shows its project and
thread labels. It follows verified updates; Refresh reconnects if the stream
disconnects. Open a selected dormant thread to read its empty conversation
from the same store. The example's session is read-only. It does not open real project
paths, create threads from the desktop, or start a provider.
Use `--check` before the executable path to verify the authorized native
snapshot and stream synchronization without displaying a window.
Use `--check-delta` to verify that the read-only client receives a new
synthetic thread after the supervisor commits it and opens its projection.

## Reopen a saved synthetic ACP transcript

With the same desktop build, run:

```sh
cargo run --locked -p t3-native-server --example bound_acp_local_session -- \
  --retained-viewer "$(realpath desktop/target/debug/t3-native-desktop)"
```

The demo sends one local synthetic prompt, retires its ACP session, and starts a
separate read-only native window for the same saved conversation. The listener
and artifact exist only while that supervisor runs. The viewer does not send,
stop, resume a provider, or open an ordinary workspace. The headless
`--retained-readonly` mode does not open a window.

## Local auth slice

Bootstrap is disabled by default. To exercise the one-time browser exchange, launch an
experimental server with a **fresh** 32-byte lowercase hex bootstrap nonce in
`T3_NATIVE_DESKTOP_BOOTSTRAP` (e.g. generated via `openssl rand -hex 32`). The
nonce is valid for five minutes and is consumed on the first successful
`POST /api/auth/browser-session` with JSON `{"credential":"..."}`. The response
contains an HttpOnly, SameSite=Strict cookie restricted to the current host,
which `GET /api/auth/session` uses to report the session. Only
`orchestration:read` is granted by default.
The session expires after one hour or at process exit, whichever comes first.
The server requires the listening IP/port in the Host header and any Origin
header to match that loopback address. Keep it local; do not forward it or
reuse the nonce. The GPUI preview only signs in when explicitly started in test-thread mode.

The browser session can mint a 30-second single-use RPC ticket with
`POST /api/auth/websocket-ticket/rpc`. Connect over
`/ws?orchestrationProtocol=2&wsTicket=...` to use `server.probe` and the
RPC heartbeat and read-only config calls. A ticket cannot grant more than the parent session and is only
for this RPC route. Do not log or share ticket URLs. Bare/media tickets, direct
cookie upgrades, general RPC methods, and full original-client startup
are not supported in this slice. The environment descriptor still doesn't
advertise general protocol-2 compatibility.

To verify the signed-in probe over a real socket, run
`cargo build --locked -p t3-native-server`, install `websockets==16.0` in a
Python virtual environment, and run
`python3 tools/smoke_rpc.py target/debug/t3-native-server`. The script uses
an isolated state directory and a fresh synthetic credential. With the
fork's original contracts dependencies installed, add
`--verify-original-schema` to decode the live config snapshot using the
original TypeScript schema. This verifies payload compatibility, not full
client startup. `subscribeServerConfig` has an initial snapshot and
cancellation, but no live change notifications yet.

## Workspace services

`--workspace-services /absolute/dir` serves the real terminal, project files,
Git/review, settings/diagnostics and scheduled-task/workflow RPC families
(`server/src/services/`) for that directory. It needs a fresh
`T3_NATIVE_DESKTOP_BOOTSTRAP` credential; the one bootstrap session then holds
the original local owner's permissions and reaches the families over a
ticketed `/ws` socket. Use a disposable state directory: terminals, worktrees
and `settings.json` are written there. Methods outside these families fail as
a defect. Each family's gaps are in `tasks/RUST-SWARM-*.md`.

Check it end to end against the original schemas (needs the original
workspace dependencies):

```sh
cargo build --locked -p t3-native-server
cd ../../packages/contracts
node --experimental-strip-types --no-warnings \
  ../../native/rust-rewrite/tools/smoke_workspace_services.mjs \
  ../../native/rust-rewrite/target/debug/t3-native-server
```

## Synthetic thread for local testing

With `--test-thread-fixture`, the authenticated `orchestration.subscribeThread`
stream recognizes `launch-check-thread`. It has the user and assistant messages from the original
desktop smoke fixture,
supports an initial snapshot or replay from a cursor, and accepts cancellation.
An ahead-of-stream cursor gets a fresh snapshot; a cursor at the current
sequence has nothing to replay. The fixture accepts the client's optional
format preferences but sends ordinary, uncompressed records. The original
decoder check in `tools/smoke_rpc.py --verify-original-schema` covers these
payloads. When enabled, the Rust server creates `native-fixture.sqlite` in
its disposable state directory and seeds the thread in a transaction. It
reads those rows again on startup and refuses an unrelated or newer schema.
This does not import or migrate the original T3 database. The option stays
disabled by default; the preview is read-only unless test sends are also
enabled.

### Native preview

Use a disposable server with `--test-thread-fixture` and pass the same
fresh `T3_NATIVE_DESKTOP_BOOTSTRAP` environment value to the desktop with
`--test-thread`. The desktop uses the local session exchange and a one-use
RPC ticket to load the two synthetic messages on a background worker.
It will not connect to a non-loopback host, use a proxy, or follow redirects.
Only one client can redeem the credential; restart the disposable server with
a new credential between attempts. The ordinary discovery preview still
works without test sign-in.

Build both binaries, then run
`python3 tools/smoke_native_thread.py target/debug/t3-native-server desktop/target/debug/t3-native-desktop`.
That test exercises the same transcript loader as the GPUI window, including
a server restart, without requiring a display. The fixture does not use a real provider.

### Optional test send

In a disposable environment only, add `--test-turn-submit` alongside
`--test-thread-fixture` and the fresh desktop bootstrap credential. This gives
the one local session an operate scope for a single subset of the original
`orchestration.dispatchCommand`: immediate plain-text `message.dispatch` to
`launch-check-thread`, without attachments or extra options. It stores the
message and a deterministic echo reply together in one transaction. Retrying
the same command does not append duplicates, even after a restart.

There is no real provider, filesystem access, or general write RPC support.
Open thread subscriptions receive committed test turns in sequence and acknowledge
each batch before the next one. The native preview follows the authenticated live subscription, resumes from
its last sequence on a transient disconnect, and deduplicates live updates
against the snapshot it fetches after a send. Its composer uses the locally
granted operate scope. It retains the
draft on failure and reuses the same command when retrying an unchanged draft.
The desktop transport check runs without a display; it does not verify visuals
or platform input handling.
Run the real-socket check with
`python3 tools/smoke_fixture_turn.py target/debug/t3-native-server --verify-original-schema`.

The fixture also supports authenticated `orchestration.getThreadProjection`
for the most recent ten user turns. The same fixture provides authenticated
`GET /api/orchestration/threads/launch-check-thread/bounded` and
`GET /api/orchestration/threads/launch-check-thread/history?cursor=...`.
Send `X-T3-Orchestration-Protocol: 2` and the local browser session cookie,
and follow opaque cursors returned by the snapshot or preceding page.
For a bounded WebSocket snapshot send `acceptBoundedSnapshot: true` when
subscribing. In the native preview, **Load older messages** appears when more
fixture history is available. Loading a page doesn't move the live cursor or
discard already loaded rows on reconnect.

The authenticated `GET /api/orchestration/shell` endpoint returns the
synthetic project's sidebar metadata and thread summary. It returns a fresh
snapshot. The native sidebar uses this endpoint to list its one synthetic
project and thread with no real project access, filesystem scanning, or
project mutations. The fixture also serves `orchestration.subscribeShell`
for a snapshot and newer thread summaries over WebSocket. It has no
historical shell replay; older cursors need a fresh snapshot.

For the disposable fixture only, `T3_NATIVE_TEST_KEYBINDINGS=1` alongside
`--test-thread-fixture` exposes the 93 original default shortcuts in the
authenticated config response. It reads no shortcut config file and does not
execute any shortcut.

## Reopen a disposable native conversation

Run `python3 tools/smoke_native_project_run_reopen.py /path/to/t3-native-server /path/to/t3-native-desktop`
to send, Stop, and settle synthetic turns through the native client, then
restart both binaries with a fresh session and read the same private scratch
database. The second client checks exact completed history and confirms that
the stopped reply stayed out. No command is resent during reopening.
The isolated generated/wire composers still own ephemeral state. This
diagnostic does not run a real provider or use an existing user database.

## Check an unconfirmed synthetic send

**Check saved history** is read-only. It does not start another turn, and it
keeps the original request and composer text unless a fresh completed row
matches the exact command, submitted text, and ACP options. Absence in the
latest page does not prove failure; use **Check run status** or retry the
same request ID. The disposable checks never run a live provider.

## Check earlier messages after reopening

Run `python3 tools/smoke_native_project_older_history.py /path/to/t3-native-server --desktop /path/to/t3-native-desktop`
against disposable state. The smoke seeds exactly 19 completed messages, then
starts a fresh listener and uses the same native reducer as **Load older
messages**. It checks that all three pages appear in order, duplicate/invalid
page boundaries cannot be merged, and a refresh retains the verified prefix.
No real conversation or provider is read.

## Bundled terminal sample

Open `--app --app-screen sample-terminal` to inspect and replay an
illustrative terminal transcript. This screen is entirely offline. It
displays limited ANSI color and bold formatting as styled text, discards
terminal movement and control strings, and does not start a shell, open
a PTY, send input, or connect to a server.

Run `--check-sample-terminal` by itself to verify the bundled output without
opening a window. This does not exercise real terminal parity.

## Bundled attachment sample

Open `--app --app-screen sample-attachments` to inspect image and file cards
from a sample message. This screen displays bundled metadata only, including
the distinct unavailable and not-bundled states. It cannot open, upload, or
download files and does not connect to a server. Run
`--check-sample-attachments` alone for a headless metadata check; this does
not exercise upload or download parity.

## Keybindings preview

Open **Keybindings** in the native app shell, or launch the desktop with
`--app --app-screen settings-keybindings`, to filter the 93 original
default bindings by command, shortcut, and context. It shows pinned
reference defaults only, not the machine's active shortcuts. It neither
loads nor modifies a user keybindings file and does not execute bindings.

To verify the native read-only config client using disposable state, run
`python3 tools/smoke_native_keybindings.py /path/to/t3-native-server /path/to/t3-native-desktop`.

## Streaming ACP composer preview

Run `bash tools/run_native_projects.sh --wire-stream-composer` to start the
native projects preview with a staged, in-memory ACP peer. While a reply
is running, the composer can show a provisional text prefix before it
settles. Stop discards the partial reply; only completed replies appear in
history. Add `--headless` to check the native client without a display.

This is a separate, explicit two-turn preview. It doesn't start a real
provider, open project files, or change the other launch modes.

Use `--wire-plan-composer` for the separate staged plan preview. It shows
two inert ACP plan steps alongside in-progress text, then clears both
when the turn ends or is stopped. Neither partial text nor the plan goes
into history. This mode also works with `--headless` to check the desktop
client without a display.

## Streaming Find rehearsal

Run `bash tools/check_search_stream_fixture.sh --interactive` from this
directory to open native Find on two fixed sample messages. The launcher
starts a fresh in-memory loopback server. Only the fixed synthetic thread
can be searched; there is no access to project files, existing chats, or
providers. Enter a query, then use Previous and Next after counting ends.

Use `--display-check` instead for the headless selection/navigation check,
or omit both flags to verify the underlying transport and cancellation.
Use `--no-build` to reuse existing debug binaries. This does not replace
the ordinary Find surface or migrate existing search data.

## Provider preview

In an isolated fixture server only, add `T3_NATIVE_TEST_PROVIDER_CATALOG=1`
alongside `--test-thread-fixture` to expose disabled Codex and ACP Registry
example rows. The native Providers screen reads authenticated
`server.getConfig`; the default provider list remains empty. The screen
does not install, authenticate, launch, save or switch a real provider.
The same opt-in enables the Registry browse/search view through the original
RPC. The catalog contains only synthetic entries, is searchable offline, and
does not fetch an agent, icon or package. The native setup draft demonstrates
selection and validation; the opt-in fixture below can save a disabled draft
without changing provider settings.
Only the explicitly enabled ACP fixture below is connected to the composer.

## Provider protocol diagnostics

`t3-native-server --probe-codex-app-server /absolute/path/to/trusted/codex`
runs only the original App Server `initialize` / `initialized` exchange
over subprocess pipes, then exits without opening a listener. It uses a fresh
temporary home and a cleared environment; this is not a sandbox, so pass
only a trusted executable. The checked-in tests use a deterministic mock
subprocess, not an installed Codex or a real provider account. No agent
turn or tool is supported by the subprocess diagnostic.

`t3-native-server --probe-mock-codex-turn` separately exercises mock startup,
thread creation, turn start, streamed text and completion. It does not
launch an executable or call a provider. It exits before opening a listener
or a state directory and is not wired into the composer.
`t3-native-server --probe-mock-codex-interrupt` checks the distinct mock
cancellation path by interrupting an in-progress turn and matching its
terminal notification to that turn. This is a protocol test, not live
provider cancellation.

For ACP, `t3-native-server --probe-acp-agent /absolute/path/to/trusted/agent`
launches only an explicitly supplied trusted executable and checks
`initialize` and `session/new` over its pipes. The diagnostic uses disposable
settings and workspace paths and clears inherited environment variables.
It is not a sandbox for the child; do not use unknown executables. It never
takes a prompt, responds to callbacks, starts the Rust server, or intentionally
uses real account data. Automated checks use a deterministic test peer, not
an installed external account or live model. A separate Linux-only test
uses a deterministic child process to verify the full ACP v1/v2 text exchange
without adding prompts to the public diagnostic. Cancellation is verified
separately on controlled streams, not against the process or desktop composer.
Add `--probe-acp-json` to the explicit command to print only the negotiated
protocol shape and version, completion of session creation, advertised
session capabilities, and immediate child cleanup. Advertised capabilities
are not exercised by this flag. Neither OS cleanup nor a successful probe
establishes protocol close, sandboxing, or readiness to send a live turn.

## Compatibility checklist

See [the workstream map](WORKSTREAMS.md) for the original surfaces and
required end-to-end evidence. The [client startup audit](CLIENT-STARTUP-PARITY.md)
maps the pinned web and mobile boot prerequisites that are still missing.

- **Implemented:** `/.well-known/t3/environment` wire shape, persistent environment identity, optional HMAC desktop readiness proof, the local cookie-based slice of `/api/auth/browser-session` and `/api/auth/session`, and authenticated probe, initial configuration and test-thread streams. The default descriptor intentionally does not advertise general orchestration protocol support. The read-only web startup fixture below advertises protocol 2 only when opted in.
- **Next:** capture and review the original and native chat windows; legacy cookie import, bearer/DPoP, pairing, and remote auth remain unported. Follow the contracts from `apps/server/src/auth` and `packages/contracts/src/environmentHttp.ts`. Use synthetic clients to compare responses, error semantics and capability flags before enabling remote binds.
- **One thread end to end:** port a provider adapter, persistence and live reconnect/replay semantics before enabling real chat. Use the deterministic fixture while adding the first real provider adapter. Keep provider CLIs as subprocesses rather than rewriting their runtimes.
- **Parity:** migrate provider settings and integrations, history and database migrations, Git/worktrees and source control, terminal/PTY, attachments/previews, jobs/MCP, remote/relay and native update, packaging and signing. Keep the existing web/mobile wire contracts and test them against the Rust server before switching.
- **Cutover:** compare release builds on the same hardware and data: cold launch to first usable window, steady idle aggregate process RSS, long-thread scrolling/frame times, and p95 request-to-render latency with a deterministic provider. Measure real-provider latency separately. No performance gain is claimed from this preview.

## Scripted chat-engine demo

Run the new engine's canned completion and Stop scenarios without launching
the desktop or a server:

```sh
bash tools/run_scripted_engine.sh --offline
```

Use the command without `--offline` if Cargo still needs to fetch locked
build dependencies. Each scenario uses its own disposable SQLite store and
reopens that store to verify the result. Completion verifies seven dispatch events and the 13 post-dispatch events
reported by the demo. The separate Stop scenario demonstrates durable acknowledgement
without a second adapter call. The demo uses only generated data and an
in-process fake adapter. It does not open existing app state, start a live
provider, or exercise the native desktop transport.

To open a read-only native window with those generated results, run:

```sh
bash tools/run_native_engine_fixture.sh --offline
```

Add `--headless` on a machine without a graphical session. The launcher
passes one bounded report to the native Rust client on stdin. It does not
start a listener or use the normal project, composer, or Stop transports.

For a one-shot interactive sample, run:

```sh
bash tools/run_native_engine_fixture.sh --interactive --offline
```

Select **Send sample** to start the fixed “Say hello” fixture. The engine
waits for the request before creating temporary SQLite data, and closing
before sending does not run it. With `--headless`, the same desktop exchange
submits automatically. The app uses private local pipes, not a network
listener. This is separate from the project composer; Stop is still a
separate scripted check, not an interactive control.

To try Stop in the native preview:

```sh
bash tools/run_native_engine_fixture.sh --interactive-stop --offline
```

Choose **Send sample**, then **Stop sample** once the turn shows Running.
The preview shows Interrupted only after the server settles and verifies
the same synthetic turn. Add `--headless` to exercise those steps
automatically. The separate `--interactive` mode still demonstrates a
completed reply; neither mode uses live providers or the normal composer.

To verify Stop delivery to the same fake turn that was started by Send:

```sh
cargo test --locked -p t3-native-server --test orch_scripted_complete scripted_stop_delivers_to_the_same_started_turn_and_reopens
```

This verifies interrupt delivery and durable acknowledgement. It then supplies
a separate generated terminal event and checks the settled run after closing
and reopening SQLite. Acknowledgement alone still does not settle the run.

## Verification

With the development prerequisites installed, `bash tools/check_port.sh`
checks both Rust builds, the synthetic conversation flow, and the original
schema. Pass `--server-only` to omit GPUI build and client checks. This suite
does not create or score any real application screenshots. The original-schema
checks also need the workspace dependencies for `packages/contracts` and
`packages/provider-acp-registry`; install them in the original workspace
before running this check. In a sparse checkout include the registry
package's `src/settings.ts`. Use the separate
[graphical capture kit](CAPTURE.md) to collect evidence from both apps.

```sh
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo check --locked --manifest-path desktop/Cargo.toml
```


## Disposable ACP draft preview

The native Providers screen can review registry and custom local ACP drafts.
To expose **Save draft**, launch the server with a fresh application state
directory, `--test-thread-fixture`, `--test-acp-drafts`, and an explicit
bootstrap nonce. Open the native app with `--test-thread` and the same fresh
nonce. Saving shows a disabled record in Providers. Confirm **Remove** to
discard one saved draft; this cannot uninstall or enable any provider. The
app does not check that executable paths exist or run them. Do not enter
secrets in draft fields.

A separately scoped browser session can use
`GET /api/native-test/acp-drafts` to list disabled draft metadata and
`POST /api/native-test/acp-drafts` with an exact loopback Origin to write an
inert draft. A separate scope-checked POST to
`/api/native-test/acp-drafts/remove` discards one validated fixture ID. The
runner exercises save, list and remove through the headless native client and
real loopback transport, not the rendered controls. These routes are not
the original settings API. They do not configure or launch a provider. The scratch
database is independent of T3 user settings and removed on clean exit.


The saved-draft **Details** view only describes the exact disabled local
draft revision currently listed. It does not display a command, verify an
installation, sign in, or create a usable chat provider. Bundled registry
metadata also does not establish whether an agent is installed.

`python3 tools/smoke_native_provider_readiness.py /path/to/t3-native-server`
checks that only disabled, metadata-only drafts are visible after reopening
a generated catalog. No executable, provider, or existing catalog is used.

## Disposable ACP chat

For test data only, run the Rust server with a fresh bootstrap nonce, a fresh
state directory, `--test-thread-fixture --test-turn-submit`, and
`T3_NATIVE_TEST_ACP_CHAT=1`. Start the native app with the same nonce and
`--test-thread --test-acp-chat`. This mode does not fall back to echo when ACP
is unavailable. The composer can send a short prompt, display partial text, and
request Stop. Cancellation is reported only after the peer confirms it.

Choose **Current New**, **Legacy Load**, or **Current Resume** to test new
ACP v2 sessions, ACP v1 load with a fixed replay, or ACP v2 resume of a fixed
session. These are deterministic test choices, not installed providers.
Load and Resume do not recover a prior user session or an interrupted turn.
A disposable turn ID is bound to its selected profile, including on retry.

The Rust transport exchanges ACP v1 or v2 frames with a deterministic
in-memory peer. On success, the user message and final reply are saved together in the
isolated fixture transcript and available through the existing thread snapshot
and cursor replay. Retrying a saved turn ID does not duplicate it, including
after a restart with the same disposable state directory. In-flight runs and
cancelled partial replies are not restored. The test API is not an original
T3 contract. It does not access an executable, registry, network provider,
or real credentials.


## Read-only local web startup fixture

To test the original browser startup wire path, use a fresh state directory and
bootstrap nonce with `--test-thread-fixture --test-web-startup`. Only this
explicit combination advertises orchestration protocol 2 and allows an already
authenticated same-origin browser cookie to open `/ws` without an RPC ticket.
The socket is read-only, requires an exact loopback Host and Origin, and never
falls back to a cookie after a supplied ticket is rejected. This mode cannot
be combined with test message sending or draft writes. Never expose it remotely.

`tools/check_port.sh` runs a loopback credentialed startup and reconnect check
using the pinned discovery, auth, config and shell schemas. The smoke harness
is not an unchanged web build; original runtime, welcome and mobile startup
still need their own end-to-end checks.

### Opt-in phased renderer session (Linux developer fixture)

`phased_renderer_session` runs one disposable, loopback-only Rust session. It
uses an explicitly supplied **trusted prebuilt** renderer directory with an
entry HTML file and Vite manifest. It does not build a renderer, run a real
provider, read your current workspace, or change normal server startup.

Build the example from `native/rust-rewrite`:

```sh
cargo build -p t3-native-server --features private-first-message-fixture --example phased_renderer_session
```

The feature-gated process test drives the example with its own generated
bundle and fresh one-shot bootstrap credential:

```sh
T3_PRIVATE_PHASED_RENDERER_EXAMPLE="$PWD/target/debug/examples/phased_renderer_session" \
  cargo test -p t3-native-server --features private-first-message-fixture \
  --test developer_phased_renderer_smoke -- --ignored
```

Supply the absolute example path in the command above if using a custom Cargo
target directory. The smoke verifies the served build bytes, creates the offered
thread, activates the server with a local process signal, reconnects with a fresh
WebSocket ticket, sends the fixed synthetic prompt, and verifies the saved reply
again after reopening the same database. Unmodified stock renderer startup and
real provider integration are not implied.

The same example supports an explicit `--discarded-stop` mode. The second
ignored smoke drives the original Stop command with its offered ID and checks
that the interrupted reply is absent after reopening. This one-turn developer
mode does not expose a live partial reply and is not enabled by default.

An explicit `--stock-cookie-upgrade` option accepts the pinned browser's
ticketless WebSocket request only on this generated loopback listener, with the
exact Host, Origin, startup query and authenticated browser cookie. The test
checks Create, cookie-only reconnect and saved reply reopen without adding a
ticket to that connection. Signed tickets remain the default. This does not
build or verify the stock renderer or broaden access to other server services.
