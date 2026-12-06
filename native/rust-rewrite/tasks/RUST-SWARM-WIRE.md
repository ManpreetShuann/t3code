# RUST-SWARM-WIRE: serve the service families over the RPC socket

- Owner: Claude (developer channel), at Manu's request. State: ready for review.
- Base: rust-rewrite 233d719e. Families merged from swarm/{vcs,files,terminal,settings,scheduled}.

## Changed

- `server/src/services/mod.rs`: `Lane`, `route` (tries each family), owner
  permission lists, and `missing_scope` now reports the contracts' legacy parent
  in `requiredScope` (`authScopeRequiredResponse`), with the permission in
  `requiredPermission`. Family tests now assert `requiredPermission`.
- `server/src/auth/rpc/service_lane.rs`: per-request tasks, Chunk/Ack stream
  flow control, Interrupt aborts the task (which drops the family's receiver),
  `*InvalidPayload` failures and unowned methods become `Die` defects, as the
  original RPC layer rejects them before a handler runs.
- `server/src/auth.rs`, `auth/rpc.rs`: `with_workspace_services`, owner session
  scopes, ticketed sockets only, 8 MiB frames on this lane.
- `server/src/main.rs`: `--workspace-services DIR`; terminals are shut down when
  the server stops.
- `tools/smoke_workspace_services.mjs`: live-socket check, every reply decoded
  with `WsRpcGroup` schemas, excess keys rejected.

## Commands and results (Dec 6)

- `cargo fmt --all --check`, `cargo clippy --locked -p t3-native-server --all-targets -- -D warnings`: clean.
- `cargo test --locked -p t3-native-server`: 477 passed, 1 ignored (base 322/1).
- Smoke, three runs: `ALL CHECKS PASSED` (19 checks: settings, host resources,
  list/read/write/search files, Git status and refs, status stream and its
  Interrupt, scheduled-task stream, terminal open/write/attach output/close,
  unported method as defect).

## Gaps

- Methods outside the five families (orchestration engine, providers, pull
  requests, issues, MCP, preview, relay, peers, device, voice) are not served.
- The lane does not yet answer `subscribeServerConfig` live updates after a
  settings or keybinding change.
- No desktop or web UI has been pointed at this lane yet.

## Wave 2 integration (Dec 6)

- Merged swarm2/{pr,forge,preview,workspace,server}: `pull_requests` (38 methods),
  `source_control` (24), `preview` (12), `workspace` (16), `server_misc` (22).
  `route` now also tries these; preview and server_misc get the connection id.
- Checks: fmt and clippy -D warnings clean; `cargo test --locked -p
  t3-native-server` 889 passed, 2 ignored; the five family schema checks pass;
  live smoke passes with `preview.list` added and a fake tag for the defect case.
- Each family's gaps: tasks/RUST-SWARM-{PR,FORGE,PREVIEW,WORKSPACE,SERVER}.md.
