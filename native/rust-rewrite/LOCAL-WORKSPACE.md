# Local workspace: opening boundary

The native Files panel currently displays a fixed sample project. The original
routes to port next are `projects.listEntries`, `projects.searchEntries`, and
`projects.readFile` in the pinned `manpreets-code` branch. This is a design
checkpoint, not a claim that the real-workspace flows are available.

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
