# T3 Code Rust rewrite

Experimental native desktop and headless server rooted at the fork's `manpreets-code` commit `02d727552763da9f5440b9c96271f8152dae2454`. The current slice is **environment discovery and desktop readiness**, not a replacement for the original app. The original desktop, server, web, and mobile sources are unchanged.

## Run

From this directory, in one terminal:

```sh
cargo run --locked -p t3-native-server -- --state-dir ./.t3-native-state
```

The server refuses non-loopback binds. This prototype has no remote authentication and must not be forwarded through a proxy, Cloudflare Tunnel, or a LAN-facing bind. Use a new state directory, never your real T3 state directory. It creates an independent environment identity and does not open SQLite databases or provider credentials.

```sh
curl --fail http://127.0.0.1:43831/.well-known/t3/environment
cargo run --locked --manifest-path desktop/Cargo.toml
```

The GPUI window reads the actual server descriptor and shows the connection state, platform and version. Its independent Cargo lockfile keeps GUI dependencies out of the server build. On Linux GPUI requires system graphics/font development libraries and a graphical session. No Electron or Node is needed for these two Rust binaries. The server remains usable on a headless system.

## Compatibility checklist

- **Implemented:** `/.well-known/t3/environment` wire shape, persistent environment identity, and optional HMAC desktop readiness proof matching `packages/shared/src/desktopReadinessProof.ts`. The descriptor intentionally does not advertise orchestration protocol support.
- **Next:** port environment pairing, scoped auth and WebSocket tickets from `apps/server/src/auth` and `packages/contracts/src/environmentHttp.ts`. Use synthetic clients to compare responses, error semantics and capability flags before enabling remote binds.
- **One thread end to end:** port a provider adapter, persistence and reconnect/replay semantics before wiring native chat. Start with deterministic provider fixtures. Keep provider CLIs as subprocesses rather than rewriting their runtimes.
- **Parity:** migrate provider settings and integrations, history and database migrations, Git/worktrees and source control, terminal/PTY, attachments/previews, jobs/MCP, remote/relay and native update, packaging and signing. Keep the existing web/mobile wire contracts and test them against the Rust server before switching.
- **Cutover:** compare release builds on the same hardware and data: cold launch to first usable window, steady idle aggregate process RSS, long-thread scrolling/frame times, and p95 request-to-render latency with a deterministic provider. Measure real-provider latency separately. No performance gain is claimed from this preview.

## Verification

```sh
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo check --locked --manifest-path desktop/Cargo.toml
```
