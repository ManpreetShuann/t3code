# Local workspace: opening boundary

The Files panel inside chat still displays a fixed sample project. A separate
Linux viewer opens approved files; the original integrated routes still to
port are `projects.listEntries`, `projects.searchEntries`, and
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
