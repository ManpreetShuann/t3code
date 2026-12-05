# Rust rewrite progress

Feature and visual parity are not complete. The TypeScript/Electron code and
real T3 user state are not changed by these passes.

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
- **Next:** Connect and test the first deterministic authenticated thread
  stream. Also capture the original's launch/chat states with fixture data
  before evaluating the native shell. Do not count a screenshot before
  both sides run.
