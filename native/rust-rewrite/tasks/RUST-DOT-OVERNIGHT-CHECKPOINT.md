# Native Rust overnight checkpoint

Base: Wave 4, `097f8ee6`. The original `manpreets-code` reference stays unchanged.
This is an experimental native app and server checkpoint, not full parity.

## What is usable here

- The native GPUI app has a sidebar entry for Appearance. System, Light and
  Dark apply in the current window, and returning preserves the prior screen.
  These settings are session-only.
- The disposable headless preview starts the native desktop and Rust server,
  submits a synthetic ACP chat, and checks Stop. Its provider is a fixture,
  not an installed provider or evidence for the new engine's end-to-end path.
  See [Preview](../PREVIEW.md).

## Backend work landed behind the transport gate

- Eleven event-only thread commands including issue link and unlink.
- Queued text edit and reorder decisions, active and pre-provider Stop
  planners, an atomic SQLite outbox with lease-fenced updates, and bounded
  thread replay selection. No worker starts automatically. The partial
  operations do not activate the original orchestration RPC.

## Verification and next work

The integrated server lib and selected orchestration suites passed 929 tests
(one ignored); the unchanged desktop subtree passed 247 non-live tests
(seven live RPC tests excluded). The desktop binary built from the integrated
tree and its disposable headless preview completed synthetic chat and Stop.
There is no matched original/native screenshot or live-provider evidence.

Next: test the new engine's first durable synthetic turn with a scoped Store,
explicit effect draining and recorded provider events. Then connect the proven
path without exposing partially implemented public methods. A graphical
host remains necessary for original-versus-native capture.
