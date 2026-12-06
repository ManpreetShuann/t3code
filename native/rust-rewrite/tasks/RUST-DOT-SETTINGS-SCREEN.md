# Native Appearance settings: color-scheme slice

- Base: `097f8ee6fccbb9f1744f17e8905fc6d2751c75d7`.
- Scope: Appearance route and the Color scheme group of the original
  `ThemeSettings.tsx`. New GPUI screen module, one registry entry, and
  a read-only accessor for the existing native appearance mode.
- Color scheme is device-only and works when the server is offline. The
  original System/Light/Dark tile order and 140 px wireframes are drawn from
  native theme tokens. System splits its preview between Light and Dark.
  Each tile takes keyboard focus and can be activated by Enter or Space.
- The selected mode is the existing native global choice, not the resolved
  light/dark tone. Picking a mode updates the shell and this screen now,
  and System observes OS changes while this screen is open.
- No dependencies, server requests, or saved-data mutations.
- Not ported: theme collections, per-theme variants, import/editor, Interface
  and Typography rows, persistence on relaunch, or navigation from the
  shell. This is reachable via `--app-screen settings-appearance`.
- Presentation and visual parity require both dark and light screenshots and
  interaction checks on a working graphical host.

## Verification

- Targeted desktop Appearance tests: three pass (registration, ordered modes
  and split preview; keyboard activation; System and explicit resolutions).
- Desktop test binary with seven unrelated live RPC tests filtered: 246 pass.
  Unfiltered tests need a current workspace-services server in their worktree.
- Desktop Clippy (`--locked --offline --tests -- -D warnings`) and scoped
  rustfmt checks pass. Host-supplied versioned XCB/XKB libraries were linked
  using temporary symlinks; no source or dependency changes for the host.
- No screenshots: cached server predates `--workspace-services`, and openbox
  and xdotool are not available here.

## Follow-up: native entry and keyboard traversal

- The existing `--app` shell exposes Appearance in the sidebar footer.
  Closing it returns to the previously displayed screen without recreating that
  screen or changing the server connection. A direct Appearance launch returns
  to the default Home screen.
- The footer keeps focus through the transition. Enter or Space activates it;
  Tab and Shift+Tab traverse registered GPUI tab stops, including the three
  mode tiles. Other modified shortcuts are not handled by the shell.
- The window shell now owns the System appearance observer, so following the OS
  works on Home after visiting Appearance and on startup before visiting it.
  This remains session-only, with no invented preference-storage path.
- This is an entry point, not the full original settings navigation. Visual
  parity and OS-specific interactive verification remain unmeasured.
