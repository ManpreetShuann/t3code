# RUST-SWARM-TERM: terminal RPC family

- **ID:** RUST-SWARM-TERM
- **Owner:** swarm worker (terminal family)
- **State:** ready for review
- **Branch:** `swarm/terminal`
- **Base SHA:** `e3ecbca9`

## Changed files

- `server/Cargo.toml`: rustix (already a dependency, `=1.1.6`) gains the
  `process`, `pty` and `termios` features. No new crates; `Cargo.lock` is
  unchanged.
- `server/src/services/terminal.rs`: method table, scope checks, registry.
- `server/src/services/terminal/wire.rs`: payload decoding that follows
  `packages/contracts/src/terminal.ts` field for field, and the tagged errors.
- `server/src/services/terminal/history.rs`: the original
  `BoundedTerminalHistory`, output sanitizer, snapshot retention and
  inherited-history neutralizing (`apps/server/src/terminal/Manager.ts`,
  `OutputProtocol.ts`).
- `server/src/services/terminal/pty.rs`: a PTY with the shell as session
  leader (rustix `openpt`, `setsid`, `TIOCSCTTY`), process-group signalling.
- `server/src/services/terminal/manager.rs`: sessions, events, streams,
  history files, shell resolution and spawn environment.
- `server/tests/services_terminal.rs`, `server/fixtures/terminal-wire.json`.

## Methods

| Method | Scope | Result |
| --- | --- | --- |
| `terminal.open` | `terminal:operate` | `TerminalSessionSnapshot`; starts or reuses the PTY |
| `terminal.attach` | `terminal:operate` | stream of `TerminalAttachStreamEvent`, snapshot first |
| `terminal.observe` | `terminal:read` | same stream, no open, `TerminalSessionLookupError` if absent |
| `terminal.write` | `terminal:operate` | void; split writes, `expectedPid`, query replies |
| `terminal.resize` | `terminal:operate` | void; smallest attached viewer wins |
| `terminal.clear` | `terminal:operate` | void; `cleared` event |
| `terminal.close` | `terminal:operate` | void; one terminal or a whole thread, optional history delete |
| `subscribeTerminalMetadata` | `terminal:read` | stream: `snapshot` then `upsert`/`remove` |

## Behavior

- Sessions are keyed by `(threadId, terminalId)` and live in one
  `TerminalManager` per `state_dir`, in a process-wide registry
  (`terminal::manager_for`, `configure`, `shutdown`).
- The shell comes from `T3CODE_TERMINAL_SHELL`, then `$SHELL`, then
  `/bin/zsh`, `/bin/bash`, `/bin/sh`, `zsh`, `bash`, `sh`, as the original
  resolves it; zsh gets `-o nopromptsp`. The spawn environment drops
  `T3CODE_*`, `VITE_*` and multiplexer variables, and sets `TERM`,
  `COLORTERM`, `TERM_PROGRAM`, `T3CODE_THREAD_ID` and `fish_features`.
- cwd errors: `TerminalCwdNotFoundError`, `TerminalCwdNotDirectoryError`,
  `TerminalCwdStatError`. Spawn failure leaves an `error` snapshot with the
  original message.
- History: 5,000 lines / 8 MiB, never cut inside an escape sequence; queries
  are stripped from history but still sent live. Persisted to
  `state_dir/logs/terminals/terminal_<base64url thread>[_<base64url id>].log`
  (SHA-256 names past 143 bytes) with a 250 ms debounce, appending until the
  file would pass twice the limit. Reopen replays it neutralized (alternate
  screen left, input modes reset). `maxHistoryBytes` bounds an attach.
- Close and replacement send SIGHUP and SIGTERM to the shell's process group,
  the terminal's foreground group and (Linux) every group in the shell's
  session, then SIGKILL after 1 s. Dropping the manager (or `shutdown`) sends
  SIGHUP and SIGKILL at once. Nothing outside the shell's session is
  signalled, and never pid 1 or the server's own group.
- Exit: `exited` with node-pty's numbers (code, or 0 and the signal).
- Activity: a 1 s poll of the foreground group sets `hasRunningSubprocess`
  and the label (`/proc/<pgid>/comm`); resizes ride on `activity` with
  `cols`/`rows`.
- Streams resubscribe from a fresh snapshot when a reader lags, as the
  original does on overflow.

## Commands and results

From `native/rust-rewrite`:

- `cargo fmt --all`: clean.
- `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings`:
  clean.
- `cargo test --locked -p t3-native-server`: 354 passed, 1 ignored
  (baseline 322 passed, 1 ignored): 18 new unit tests, 14 new integration
  tests in `tests/services_terminal.rs`. The integration file passed three
  runs in a row; no `sleep 100x` or stray `/bin/sh` was left afterwards.

Schema decode, from `/home/claude/t3code/packages/contracts` with scripts
kept outside the repo in `/tmp/terminal-schema/`:

- `T3_TERMINAL_FIXTURE_WRITE=$PWD/server/fixtures/terminal-wire.json cargo test --locked -p t3-native-server --test services_terminal responses_match`
  writes the normalized responses of a real session (pid, times, sequences,
  history and output text replaced); without the variable the test pins them.
- `node --experimental-strip-types --no-warnings /tmp/terminal-schema/decode.ts <worktree>/native/rust-rewrite/server/fixtures/terminal-wire.json`:
  `21/21 samples decoded`, each with its method's own success, stream or
  error schema from `WsRpcGroup`, through `Schema.toCodecJson`, with excess
  keys rejected. Covers every method's success (or chunk) and the
  `TerminalSessionLookupError`, `TerminalCwdNotFoundError`,
  `TerminalProviderInstanceNotFoundError`, `TerminalProcessChangedError`,
  `TerminalWriteError` and `EnvironmentAuthorizationError` failures.
  A mutated copy (extra key, string signal, missing key) fails 4 of 4.
- `node --experimental-strip-types --no-warnings /tmp/terminal-schema/payloads.ts`:
  `21/21 payload verdicts match` between the Rust decoder's accept/reject
  and each method's `payloadSchema`. This found two differences, now fixed:
  `env` entries with invalid names are skipped (not rejected) like
  `Schema.Record`, and `subscribeTerminalMetadata` accepts any non-null
  payload like `Schema.Struct({})`.

## Integrator notes

- Route the eight tags to `services::terminal::dispatch`. To give each
  WebSocket connection its own viewer (split pastes, query replies and grid
  sharing are per viewer in the original), call
  `services::terminal::dispatch_for_viewer(ctx, connection_id, tag, payload)`
  instead; plain `dispatch` uses one shared viewer.
- Call `services::terminal::shutdown(&state_dir)` when the server stops so
  shells end with it; the registry otherwise keeps them for the process.
- `terminal.attach`, `terminal.observe` and `subscribeTerminalMetadata` are
  `Dispatch::Stream`; a stream's task ends when its receiver is dropped.
- Malformed payloads return `Dispatch::Failure` with
  `{"_tag":"InvalidPayload","method","message"}`. The original fails these
  with a decode defect, which the seam has no variant for.

## Remaining gaps

- `providerInstanceId`: no provider registry here, so it always fails with
  `TerminalProviderInstanceNotFoundError` (provider environments are not
  merged).
- No worktree recovery before open, workspace leases or thread locks beyond
  one manager mutex; no legacy history migration.
- Subprocess detection uses the terminal's foreground group, not the
  original's `ps` tree walk; non-Linux has no label.
- `closeIdle`, `closeOnSettle` and `restart` exist only inside the original
  server, not as RPC methods, and are not ported; `stopOnSettle` is stored
  but has no effect.
- Output events are not coalesced over the original's 2 ms window, and the
  original's canonical-line wait before raw input is not ported.
