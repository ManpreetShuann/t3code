# Try the native Rust desktop preview

This is a source-based preview of the `rust-rewrite` branch, not a drop-in
replacement or a signed installer. From that branch's repository root, run:

```sh
cd native/rust-rewrite
bash tools/run_preview.sh
```

The command builds the Rust server and GPUI app using locked dependencies,
starts a server on a free local-only port, and opens a window on that server.
Add `--read-only` to browse the seeded thread and sample registry without
enabling Send or draft writes. With `--headless --read-only`, the desktop
client prints the seeded transcript and exits.

No Electron, Bun, Node, login, API key, or original T3 data is required. First
builds download Rust crates and can take several minutes; reruns reuse builds.

## Before you run it

- Install a recent stable Rust/Cargo toolchain, a C compiler/linker, and
  `openssl` on your PATH. Leave a few GB free for build artifacts.
- **Linux desktop:** launch from a local Wayland or X11 session with working
  Vulkan graphics. On Ubuntu/Debian, common development prerequisites are
  `build-essential pkg-config clang libclang-dev libfontconfig1-dev
  libfreetype6-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev`.
  Install a working Vulkan driver for your GPU; a server with no desktop
  session cannot show the GPUI window.
- **macOS:** requires Xcode with the Metal toolchain available. A native
  macOS build and window have not yet been verified. No signed `.app` or
  installer is shipped.
- On a headless Linux box, append `--headless` to run the real local
  client/server ACP Send/Stop check instead of opening a window. This
  still links GPUI, so the Linux build dependencies still apply. Use
  `--offline` only if all required Cargo dependencies are already cached.

## What to try

1. Open the sample thread in the sidebar. Type a short test message and
   click **Send**. Try **Stop** while a reply is still streaming.
2. Try **Current New**, **Legacy Load**, and **Current Resume**. These
   exercise deterministic ACP test sessions, including seeded history;
   they don't resume your original T3 sessions. Try **Fixture Alternate** and
   **Fixture Baseline** to exercise different negotiated ACP options; both are
   deterministic test choices, not live models.
3. In **Providers**, browse/search the sample ACP Registry or try saving a
   disabled configuration draft. Use **Edit name…** to change its display name
   (leave it blank to use the instance ID). You can also confirm removal of
   one draft without affecting the others. Nothing is installed, executed, or
   uninstalled. Never enter secrets or real provider credentials.

Start with `--appearance=dark` (default), `--appearance=light`, or
`--appearance=system`. The sidebar offers **Dark**, **Light**, and **System**
for the current session. System follows the appearance reported by GPUI.
The choice applies to chat, Files, and Providers and is not saved.

Committed messages have a **Copy message** button for their original text.

Press **Ctrl+K** (Linux) or **Cmd+K** (macOS) to switch between the seeded
thread and Providers. To search the loaded chat, open **Find** or press
**Ctrl+F** (Linux) / **Cmd+F** (macOS). Enter moves to the next result,
Shift+Enter goes back, and Escape closes Find. The active message is outlined.
Find starts with loaded messages. If earlier messages exist, **Include older**
loads the rest of the stored test thread and adds it to the search.

Open **Files** in the chat header to expand folders and select a file in the
seeded project. **Content** shows numbered source lines, and **Diff** shows
the sample change to `README.md`. Unchanged files have no diff. In the
panel, use Up/Down and Enter to select a file and Left/Right to switch
between Content and Diff. To filter the sample tree, click **Search files…**
or press **Ctrl+F** / **Cmd+F** while Files is focused. Up/Down and Enter
select a match. Escape or Clear clears the query; Escape in an empty query
returns focus to the tree. The preview does not scan your machine or open
real files.

In a wide window, drag the Files pane's left edge to resize it. With the
resize handle focused, use Left/Right or Home/End. The compact overlay
does not have a resize handle.

Close the app (or press Ctrl-C in the launcher terminal) to stop the
server and remove the temporary transcript, drafts, and private server log.
Each run starts fresh. Do not expose the preview through a proxy, tunnel,
or LAN. Live providers, real project operations, migration, original
web/mobile replacement, and the 95% visual parity target are not verified.

For the separate Linux viewer that opens only explicitly named local files,
see [the approved local workspace preview](LOCAL-WORKSPACE.md#try-the-separate-linux-preview).

## Try the newer app shell

```sh
bash tools/run_preview.sh --app
bash tools/run_preview.sh --app-screen=settings-appearance --appearance=system
bash tools/run_preview.sh --app --headless
bash tools/run_preview.sh --app-screen=settings-worktrees
```

This opens the registered **Home**, **General Settings**, and **Appearance**
screens in the newer GPUI shell. **Worktrees** shows read-only environment
defaults for the base branch, submodule policy, and branch naming. **Open sample thread** in the sidebar shows
the fixed disposable transcript and never enables a composer. You can also
open it directly with `--app-screen=sample-thread`. It always uses the disposable read-only
server. Local controls can change the window's state, but this mode does not
enable chat writes, real workspace access, real providers, or preference
persistence. Use the default launcher above for the older synthetic chat and
Stop demo. Add `--headless` to check the same native client's read-only
connection and sample snapshot without rendering. Visual parity has not been
verified.

## Try the original-protocol chat in one command (Linux)

```sh
bash tools/run_preview.sh --original-chat
bash tools/run_preview.sh --original-reopen
```

**Original chat** asks for a thread title in a native dialog. In that thread,
send a message and wait for the reply, then send again. Click **Stop** on either
turn; stopping the second leaves the first reply visible. **Original reopen**
opens a separate one-message demo. Let the reply finish, then close the chat
window to open the same saved reply in a read-only window.

Add `--headless` to check two completed sends on the same thread or the
read-only saved reply, respectively, without a Linux display. The chat launcher
uses a new local SQLite database and a simulated ACP peer. It deletes the demo
data on exit and never opens your existing projects, provider account, or T3
database. These commands do not ship a production app or claim visual parity.

### Check two turns on the selected preview thread

```sh
bash tools/run_preview.sh --selected-two
bash tools/run_preview.sh --headless --selected-two
```

The Linux window opens one selected thread from a fresh disposable catalog.
Send a prompt, let the simulated reply finish, then send one follow-up.
The headless command sends two generated prompts and verifies both replies
on the same session. Neither mode uses an existing workspace or signs in
to a provider. This preview does not offer Stop; the separate Stop previews
are unchanged.

To try stopping the second simulated turn instead, use the separate mode:

```sh
bash tools/run_preview.sh --selected-two-stop
bash tools/run_preview.sh --headless --selected-two-stop
```

The first reply finishes normally. On the follow-up, **Stop** interrupts
the simulated reply without removing the first reply. Stop is not offered
for the first turn. Neither command uses a real provider.

### Save a synthetic preview and open it later

From the Rust rewrite directory on Linux:

```sh
bash tools/run_preview.sh --archive-save="$HOME/t3-preview-archive"
bash tools/run_preview.sh --archive-open="$HOME/t3-preview-archive"
```

In the first window, send one test message, wait for the simulated reply,
and close the window. Choose an unused path under your own home directory:
the launcher creates a private archive and will not overwrite anything.
An unsent or unfinished reply is not archived.

The second command opens the saved transcript offline without starting a
server or provider. The archive holds the title, prompt, reply, and completion
time as plain text in a private JSON file. It stores no database, tokens,
project path, or provider session, and cannot resume the chat. Use **Find**
or Ctrl+F to search the displayed prompt and reply without any online lookup.

Add `--headless` to either command to check it without drawing a window.
Headless save uses generated test text. Both commands accept `--no-build`
to reuse binaries built from this checkout.

To save two completed simulated turns, use the separate headless save mode
with a new path. The same offline opener accepts one- and two-turn archives:

```sh
bash tools/run_preview.sh --headless --archive-save-two="$HOME/t3-two-turn-archive"
bash tools/run_preview.sh --archive-open="$HOME/t3-two-turn-archive"
```

This mode uses two generated prompts. It saves both prompt/reply pairs in
order, not a resumable provider session.

## Check the scripted Rust backend

```sh
bash tools/check_port.sh --fixture-only --server-only
```

This runs scripted Start, text, completion, and Stop checks against disposable
SQLite state. It also checks that stale startup or lease state is refused,
that reconnect windows remain bounded, and that the read-only shell answers
over a real loopback connection.
It needs Python with `websockets==16.0`. Omit `--server-only` to also build
GPUI and run both headless native previews. It does not run the original
runtime, launch a real provider, or verify a rendered window.

## Standalone project and thread browser

```sh
bash tools/run_native_projects.sh
```

This is a separate native window for creating, selecting and renaming
project and thread metadata, not a new chat backend. It starts empty
and discards state when you close it. To keep records, create a dedicated
private directory and use `--state-dir /absolute/path`. Do not use an
existing T3 database or a workspace directory. The server does not open
project files, create folders, run tools, or launch providers in this mode.

Use `--headless` to check the client/server connection without a display.

In the project browser, clicking **Dark**, **Light**, or **System** saves
that choice in the preview catalog. An explicit launch option such as
`--appearance=light` only overrides the saved choice for that launch;
it does not change the saved setting. Persistent choices require keeping
the private `--state-dir`. Other disposable preview windows keep their
existing session-only behavior.

On Linux, you can also open an independent read-only Files screen in the
catalog via [a launch-approved manifest](LOCAL-WORKSPACE.md#open-approved-files-in-the-native-project-browser).
It does not associate the directory with a catalog project or chat.

Within a project, select a thread to archive it. Archived threads are
shown separately under the same project. Select one to restore it.
This metadata-only archive never deletes a thread or touches a workspace.
In the ordinary native metadata preview, select a project and use
**Pin project** or **Unpin project**. Pinned projects sort above the
others. This changes only app-owned catalog metadata and is unavailable
in the simulated chat previews. The disposable catalog is not retained
unless you started the ordinary preview with a dedicated state directory.

Select **Pin thread** to keep an active thread above the others in its
project, or **Unpin thread** to return it to the regular list. Archiving
preserves the pin, so restoring the thread brings it back to the pinned
section. Pins persist if you keep the private state directory. The
optional `--rpc-pin-compat` launcher switch enables the original pin and
unpin write commands for an authenticated non-chat catalog. Both paths
share saved state, but the switch does not provide the original clients
with thread reads or live pin events.

### Try Send and Stop through ACP in the project browser

```sh
bash tools/run_native_projects.sh --wire-composer
```

Select one of the two seeded threads and send a short test message. The Rust
server sends it over ACP v2 to a simulated peer inside the server process.
The peer returns a fixed reply after two seconds, or confirms **Stop** if you
cancel in time. Each thread permits one turn. Completed replies appear in
history; stopped turns do not. The local catalog is read-only and the
temporary database is discarded when the launcher closes.

Add `--headless` to verify Send, Stop, exact replay, and history through the
same Rust client without opening a window. No real model, provider
executable, credentials, or existing T3 state is used. This mode cannot be
combined with the separate two-turn `--generated-composer` preview.

To try the separate, bounded two-turn ACP preview instead:

```sh
bash tools/run_native_projects.sh --wire-two-composer
```

Both prompts use the same in-memory ACP session. Each seeded thread has two
slots; a confirmed Stop also consumes a slot. Only completed replies show in
history. This uses the same disposable catalog and loopback authentication,
without external providers or access to existing project files. The older
`--wire-composer` mode remains one turn. Add `--headless` to check both
completion/Stop orders, preserved history, exact retries, and third-turn
rejection through the native client.

### Send a synthetic ACP message in a project thread

```sh
bash tools/run_native_projects.sh --synthetic-chat
```

Create or select a thread. Opt-in chat runs only a built-in in-memory ACP
test peer, not an external model, tool, account or workspace. The native
window labels the mode. User and fixture messages are stored together
in the selected thread; closed or archived threads retain their history.
Supply a dedicated `--state-dir` to keep the preview records across
launches. Do not use an existing T3 workspace or credential.

In synthetic chat, reply text appears as it arrives. **Stop** requests
cancellation before the completed reply is stored. The draft remains
available if Stop is confirmed; only completed replies are in history.
Use Ctrl/Cmd+Z to undo a draft edit and Ctrl/Cmd+Shift+Z to redo it.
This history is local to the current editor; loading a different draft or
clearing after a confirmed send starts fresh.
In the project chat composer, Shift+Enter inserts a new line and Enter
sends. Long lines wrap visually without modifying the draft. Titles and
search fields remain single-line. Drag to select across visible chat lines, double-click a word, or
triple-click to select the hard line.

Use Ctrl/Cmd+K to switch between existing projects or threads by title.
The picker highlights matching text in the result and its project name.
Quick Switch accepts search words in any order within a title, or a
quoted phrase for adjacent whole words.
Use Ctrl/Cmd+B or **Toggle Sidebar** to hide or show the project list.
Drag the divider to resize the sidebar, or focus it and use Left/Right
or Home/End. The width is kept for the open window only.
Each project's disclosure arrow folds its thread rows without closing the
open chat. Archived threads are excluded unless you check **Include archived**.
Use Ctrl/Cmd+Shift+[ or Ctrl/Cmd+Shift+] to move to the previous or next
active thread in sidebar order, including pinned threads. These shortcuts
do not wrap at the ends or navigate away from an in-flight send.

The synthetic thread composer can also select a session path (Current
New, Legacy Load, or Current Resume) and a fixture model before sending.
These exercise different ACP negotiations without connecting a provider.

With **Current New** and a draft, **Send with permission demo** asks the
in-memory peer for one generated message. Choose **Allow once** to show it
or **Deny** to show a denial. Ordinary **Send** does not request permission.
**Stop**, closing the window, or letting the prompt expire never approves
the request. This does not run a tool or grant any actual permissions.

**Send with Preview Tasks** exercises a separate generated ACP scenario.
While the reply is running, **Tasks** shows progress and can expand to all
steps. The list disappears when the run stops or finishes and is never
saved as a chat message. Ordinary **Send** is unchanged.

To test those paths without a window, pass `--headless --synthetic-chat`
without `--state-dir`. That writes only generated test rows into disposable
state, which the launcher removes on exit. Headless with an explicit state
directory remains read-only.

Completed replies render supported Markdown. Use the message's **Copy**
control to copy its original text, not the rendered formatting. After all
saved pages are loaded, **Copy saved conversation** copies the selected
thread’s title and saved user and assistant text. It excludes unsent drafts,
live replies, and provider details.

In a thread, Ctrl/Cmd+F searches the loaded saved messages. Load older
messages to include them in Find. Escape closes Find and returns focus.

In the project view, **Search saved messages** searches across saved
synthetic chat threads, including messages not already loaded. Archived
threads are opt-in. Select a match to open its thread. This does not
search drafts, live replies, providers or files.

### Save a disabled local ACP draft

```sh
bash tools/run_native_projects.sh --acp-drafts
```

Open **Providers** to review and save a disabled local ACP draft. You can
list, rename, clear the display name or remove it with confirmation. The
command and each argument are literal configuration, not a runnable
shell line. **Review draft** shows the exact executable and arguments
before **Save disabled draft** stores them. **Back to edit** returns to
the form without saving. Do not enter passwords, tokens, or other secrets. No provider
is installed, enabled, signed in or launched.

By default, closing the launcher deletes its disposable state. Use a
dedicated private `--state-dir` to keep drafts across restarts. The
original T3 database and settings are not imported or modified.

**Browse ACP Registry** in Providers opens a bundled reference list from
the pinned fork. Type to filter by agent name or ID, press Enter to search
immediately, or use **Clear search** to browse again. **Details** expands a
result's bundled description. This is not a live catalog or an installer,
and versions are not checked.

### Isolated original dormant-thread projection

The server's `--test-dormant-projection` mode is a separate integration
fixture, not the native project launcher. It requires an explicit random
`T3_NATIVE_DESKTOP_BOOTSTRAP` and an existing, empty private absolute
`--state-dir`. It seeds one generated root in a temporary child and
removes that child on normal shutdown. Nothing is imported. Only the
same-origin, authenticated projection read is exposed over a one-use
RPC ticket; streams, messages, providers and writes are not available.

Run `python3 tools/smoke_dormant_projection.py /path/to/t3-native-server`
against the built binary to verify the disposable flow. Add
`--verify-original-schema` if the pinned TypeScript dependencies are
installed to check the response and error with the original decoder.

### Replace a disabled provider command

In an enabled native ACP draft catalog, use **Replace command** on a
disabled local draft. Enter the complete new executable and literal
arguments, review them, and confirm. The previous values are not shown.
The ID, display name, accent and disabled state stay unchanged. Nothing
is launched. If a revision conflict occurs, reload and review again.

To verify the catalog lifecycle through the native desktop client without
opening a window, use a fresh disposable metadata catalog:

```sh
bash tools/run_native_projects.sh --headless --catalog-lifecycle
```

This checks Unicode rename, reversible archive, restore, pin and unpin,
and exact command replay. It refuses existing state directories and any
chat, approved Files, Git or compatibility mode.

To verify saving and editing an unsent draft through the native client:

```sh
bash tools/run_native_projects.sh --headless --draft-lifecycle
```

This check uses a fresh disposable catalog. It covers revision conflicts,
archive and restore, clearing, and isolation from other threads, without
sending a chat message or connecting a real provider.

The server's `--enable-search-stream-fixture` mode is a separate, read-only
diagnostic for `orchestration.searchThreadStream`. It accepts an explicit
bootstrap and a loopback address only, serves a fixed synthetic thread from
in-memory SQLite, and does not open the ordinary WebSocket, saved catalogs,
or mutation routes. Its integration test exercises the provisional and final
frames, exact acknowledgments, cancellation, and single-use fixture tickets.

### Read-only titles from a copied original project (Linux, opt-in)

The original-format reader and native view are separate example binaries. The
reader requires an independently chosen project ID and an absolute path to a
closed, private **copy** of the SQLite snapshot in rollback-journal format.
Do not point it at a live original T3 state directory or database. The view
receives only that project's title and saved thread IDs/titles, with no chat,
paths, scripts, provider session, writes, or default application changes.

From the Rust rewrite directory, build these examples separately:

```sh
cargo build --locked -p t3-native-server --example read_copied_project_catalog
cargo build --locked --manifest-path desktop/Cargo.toml --example copied_project_navigation
```

Pass their absolute binary paths to
`bash tools/check_copied_project_navigation.sh SERVER_READER NATIVE_VIEW`
to run the disposable headless smoke. For an approved copy, run the reader
with `--copied-snapshot /absolute/private/copy.sqlite --project PROJECT_ID`
and pipe its stdout into the native example with `--project-id PROJECT_ID`.
Back and Forward navigate titles only. The graphical window still needs
visual verification; this is not an original-client or provider migration.

For one independently approved saved thread, pass `--thread THREAD_ID` to
the same offline reader. It emits a different, scope-bound frame containing
only literal user and assistant text from completed local turns. It does not
follow forks or load tool cards, attachments, pending turns, or provider
references. Build the optional `copied_thread_text` desktop example and pipe
the text frame into it with matching `--project-id PROJECT_ID --thread-id
THREAD_ID`. Its read-only view pages the saved items without starting a
session. The generated smoke script accepts this viewer path as a third
argument. No real database or graphical window interaction is tested by
that smoke.

To browse more than one independently approved saved thread in the same
project, use the opt-in bundle mode. List the exact same approved thread IDs
in the same order on both sides of the pipe (one to four distinct IDs):

```sh
"$SERVER_READER" --copied-snapshot /absolute/private/copy.sqlite \
  --project PROJECT_ID --bundle --thread THREAD_A --thread THREAD_B |
  "$NATIVE_NAV_VIEW" --bundle --project-id PROJECT_ID \
    --approved-thread-id THREAD_A --approved-thread-id THREAD_B
```

Here `NATIVE_NAV_VIEW` is the absolute path to the `copied_project_navigation`
desktop example. The bundle contains only completed user and assistant text
for the listed threads. It does not discover or open other threads, start
a provider, or modify the copy. Keep the pipe local and do not redirect the
reader's output into logs. Add `--headless` to the viewer when checking the
pipeline against a generated disposable snapshot. That check does not
verify visual appearance or live provider behavior.

### Open a saved project copy from the native Projects window (Linux, opt-in)

Build the `t3-native-desktop` binary with the desktop manifest. Use the
same reader and independently approved roster as above:

```sh
"$SERVER_READER" --copied-snapshot /absolute/private/copy.sqlite \
  --project PROJECT_ID --bundle --thread THREAD_A --thread THREAD_B |
  "$NATIVE_DESKTOP" --native-projects --approved-copy-bundle-stdin \
    --approved-copy-project-id PROJECT_ID \
    --approved-copy-thread-id THREAD_A --approved-copy-thread-id THREAD_B
```

Select **Open saved project copy**. **Back to Projects** or Escape closes the
read-only pane. The copy launch requires a local anonymous pipe, opens no
server connection and does not import the copied IDs or text into a live
catalog. An ordinary launch does not read stdin or show the copy button.
