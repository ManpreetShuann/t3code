# Local workspace: opening boundary

File previews normally show the fixed sample or no files. On Linux, the
standalone viewer, fixed chat preview and native project browser can open
a separate list of explicitly approved files. The original integrated
routes still to port are `projects.listEntries`, `projects.searchEntries`, and
`projects.readFile` in the pinned `manpreets-code` branch. This is a design
checkpoint, not a claim that general real-workspace flows are available.

## First real directory

- The operator selects one directory at local startup, with explicit user
  intent. Do not introduce an HTTP or WebSocket command that picks a root.
  Reject ambiguous, unavailable, or unsupported roots without falling back
  to the working directory, home, fixture state, or a best guess.
- Issue a separate read-only workspace capability on the loopback listener.
  Require exact Host and Origin and an authenticated local session.
  The test-thread and original-browser compatibility sessions must not gain
  access to local files. Do not expose an absolute host path on the wire.
- Start with one small, explicit manifest of approved file paths. File names or
  extensions are not proof the contents contain no secrets. Use disposable
  projects only in automation and tests; do not scan the user's files for
  validation. The manifest authorizes the selected relative names, not
  immutable bytes: edits to an approved file can change its contents. Recheck
  authorization if a root or approved manifest changes.
- Keep a pinned root descriptor and resolve a whole relative path beneath it.
  Never fall back to path canonicalization followed by a separate open. No
  links, nested mount crossings, binaries, special files, hidden data or
  credentials. Preserve a stable public error for denied/missing paths
  without echoing private paths. Keep limits for entries, depth and bytes.
- Surface an unavailable or read-only state clearly in GPUI. Never silently
  replace an unavailable local project with a sample that looks real.

## Before advertising support

Exercise both the user-facing native entry point and the Rust server on a
disposable directory, and test explicit opt-in, disabled defaults, bad
Host and Origin, no session, removed files, boundary rejection, unreadable
and capped inputs, and stale client selection. Check matching native panels
for text and keyboard behaviors. Linux-specific confinement must not be
marketed as macOS or Windows support; do not run a weaker path on unsupported
kernels. Add platform-specific boundaries before shipping broad support.

## Try the separate Linux preview

The first viewer opens a small, explicit list of relative source paths.
From `native/rust-rewrite`:

```sh
bash tools/run_local_workspace.sh /absolute/path/to/project README.md src/main.rs
```

Use only files you intend to open in the preview. Do not list credentials
or private configuration. The viewer displays relative paths from your
manifest, lets you find and open a file, and renders numbered text.
Add `--appearance=light` or `--appearance=system` before the directory,
or use **Dark**, **Light**, or **System** in the viewer for the current
session. These options do not change the desktop system setting. Reload
re-reads the manifest view; reopening a file reads the current bytes at its
approved path. There is no directory scan, editing, Git diff, terminal,
provider, or import of your original T3 state in this mode.

The launcher starts a separate loopback listener with a fresh per-launch
secret, does not enable browser or fixture routes, and stops its child
server when the viewer closes. Keep it local: do not put this service
behind a proxy, forward it, or bind it on another interface. Marked
paths can be unavailable on older kernels, non-Linux systems, or
unsupported filesystems; the viewer does not use a weaker fallback.

To exercise the same Rust transport without a display, add `--headless`
before the absolute directory. This checks the first approved file and
does not print its name or contents. When testing the port, use a
disposable directory and generated source text.

## Open approved Files beside the disposable chat

On Linux, using the same requirements and explicit manifest as the separate
viewer:

```sh
bash tools/run_approved_files_chat.sh /absolute/path/to/project src/main.rs Cargo.toml
```

Open **Files** from the chat header. At wider window sizes the panel is
docked; in a compact window it takes the chat column until closed. It is
labeled as a read-only approved project. This mode does not offer the
sample project's Diff tab or substitute sample files if a read fails.

The chat still uses its own generated test data. The launcher starts two
independent loopback listeners and passes different credentials to the chat
and Files clients. Opening, searching or reading a file does not attach it
to the chat, make it available to simulated providers, or update the
project. You can pass `--read-only` to disable test chat writes and
`--headless` to verify both services without displaying paths or contents.
Ordinary `run_preview.sh` and the separate workspace viewer remain
available. Native graphical and visual-parity checks are still pending.

## Open approved Files in the native project browser

On Linux, launch with one directory and the exact relative files you want
to preview. Put `--approved-files` last:

```sh
bash tools/run_native_projects.sh --approved-files /absolute/project README.md src/main.rs
```

The catalog shows **Approved Files** in its header. The separate Files
screen offers search, folder expansion, numbered text and **Reload files**.
When search is clear, click or focus a parent breadcrumb above a preview
to reveal it in the loaded tree without reading any other document.
Reload keeps still-valid navigation and reads the selected approved path
again; it never shows stale bytes while waiting or after a failed read.
Use **Back to projects** to return. The same manifest applies for this
launch only. It is not bound to a project or thread and is never saved in
the catalog, added to chat, or sent to a provider.

The metadata server and the read-only Files server use separate numeric
loopback listeners and distinct credentials. The app never substitutes
sample contents if the local file cannot be read. By default there is no
approved Files screen or service. Add `--headless` before
`--approved-files` to verify the launch on disposable files without
printing names or contents. Graphical interaction and visual parity
remain to be checked.

To restrict the view to an existing native catalog project and its threads
for this launch, provide its canonical project UUID. Keep the Files
manifest last:

```sh
bash tools/run_native_projects.sh --state-dir /absolute/private/catalog \
  --approved-files-project PROJECT_UUID \
  --approved-files /absolute/project README.md src/main.rs
```

This selects the bound project at launch. The Files control is unavailable
in other projects, even when their titles are identical. The path and
binding are never saved in the catalog. Reapplying the option is necessary
on a later launch, and access is still only to the explicitly listed files.

## Preview the native two-turn composer beside one approved file

On Linux, use a disposable directory containing one text file. This mode
keeps the two-turn composer and the read-only Files panel in the same native
project window without sharing their listeners or credentials:

```sh
bash tools/run_native_projects.sh --wire-two-with-approved-files \
  --approved-files /absolute/disposable/project README.md
```

Put the manifest last. Open **Approved Files** to inspect the single listed
file. Its contents are not attached to prompts, stored in chat history, or
sent to the in-memory ACP peer. This preview does not connect to a real
provider or accept persisted state, Git, or other composer modes.

Add `--headless` before `--approved-files` to verify both services without
displaying file names or contents. A successful headless run prints
`Native combined composer and approved Files verified.`. This is not a
verification of the rendered window.

## Store workspace identity without granting Files access

Select a project and use **Copy project ID**. Close the running preview
before using this offline command on its dedicated private catalog:

```sh
cargo run --locked -p t3-native-server -- \
  --link-native-project-workspace PROJECT_UUID \
  --native-project-workspace-path /absolute/canonical/project \
  --state-dir /absolute/private/catalog
```

This records which existing local directory the project belongs to. It
does not enumerate or read files, run Git, or share that path through the
current catalog API. The Files manifest and its separate authorization
still apply. Linking never replaces a different saved path; an exact retry is safe.

### Read the Git index of a linked Linux project

With the same private catalog, start the browser with:

```sh
bash tools/run_native_projects.sh --state-dir /absolute/private/catalog --git-index
```

Select the linked project and open **Git Index**. It shows tracked paths,
modes and conflict stages from the existing SHA-1 Git index version 2.
It does not show staged-vs-unstaged changes or untracked files. No Git
executable, repository configuration or worktree file is opened in this
mode. Linked worktrees, split/sparse indices, symlinked index paths and
other versions are not supported. Index access is off by default and is
separate from the approved Files manifest.

### Compare one approved file with its Git index entry

Start the native project browser on Linux with an explicit manifest
and put `--approved-files-git-compare` before that manifest:

```sh
bash tools/run_native_projects.sh --approved-files-git-compare \
  --approved-files /absolute/project README.md
```

Open Approved Files, select a ready text file and choose **Compare with
index**. The separate Files listener reads that approved file and the
fixed SHA-1/v2 index under the same pinned root. It does not open any
other working file, run Git, display blob IDs or send content to chat.
The answer compares literal bytes only. Line endings and clean filters
can produce a different result from Git status. Missing, unsupported or
corrupt indices are not treated as matching. Nothing is enabled without
the explicit launcher option.

If the directory moved or you want to revoke that association, close the
preview and run:

```sh
cargo run --locked -p t3-native-server -- \
  --unlink-native-project-workspace PROJECT_UUID \
  --native-project-workspace-path /exact/saved/project/path \
  --state-dir /absolute/private/catalog
```

The supplied path must match the stored path. The directory need not
exist. Unlinking removes metadata only and never deletes files or chat.

On Linux, Git Index checks the device and inode from the open workspace
directory against the identity recorded at explicit linking. If upgrading
a catalog with an older unverified link, repeat the link command for the
same existing directory to enable Git Index. A replacement directory at
the same path instead requires the exact offline unlink and a fresh link.
This guard does not make a repository authentic or guarantee an inode was
never reused.

To enable the separate **Read HEAD** button inside **Git Index** on Linux,
add `--git-head` to the same desktop command using `--git-index`. It
displays the linked metadata's local branch label or **Detached HEAD**.
Reading HEAD does not follow the ref, verify a commit exists, or show
working-tree status. Opening the index does not request HEAD automatically.
