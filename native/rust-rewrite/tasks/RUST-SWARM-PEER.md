# RUST-SWARM-PEER: peer environment links

- **ID:** RUST-SWARM-PEER
- **State:** ready for review
- **Branch:** `swarm3/peer`
- **Base SHA:** `86a945cb`
- **Methods:** 10 of 10 (`peerLinks.*` in `WsRpcGroup`)

## Changed files

- `server/src/services/mod.rs`: one `pub mod peer_links;` and one dispatch
  line before the final scheduled call. Nothing else touched.
- `server/src/services/peer_links.rs`: the family entry. The method table
  with scopes, the free `dispatch`, `PeerLinks` (with
  `PeerLinks::new(own_loopback)` so a test can say loopback is another
  machine, standing in for the original's `LoopbackHost` reference), the
  decode-then-authorize `run`, the beta gate, and the ten handlers.
- `server/src/services/peer_links/`
  - `decode.rs`: strict payload decoding mirroring the Effect schemas
    (trimmed non-empty strings, the access literals, `optionalKey`).
  - `clock.rs`: `now`, JavaScript-shaped ISO formatting, parsing,
    comparison.
  - `host.rs`: the original's `normalize`, `isLocalLoopback`, `isTailnet`.
  - `http.rs`: the family's HTTP client. Raw TCP for `http`, `curl -i
    --no-buffer` for `https` (the pattern `server_misc/http.rs` uses), JSON
    and form bodies, bearer auth, and a chunked-framing-aware line reader
    for SSE.
  - `links.rs`: the link store, `state_dir/peer_links/links.json` plus
    `state_dir/peer_links/tokens/<secret_name>` at mode 0600, and the
    tagged error builders.
  - `peer.rs`: the peer descriptor probe, `answeringAs`/`answeringAt`,
    the MCP OAuth sign-in (register, decision, token, revoke, PKCE S256)
    and client pairing.
  - `relay.rs`: the thread relay (`/api/links/thread/{history,item,stream}`),
    status and failure mapping, link-expiry renewal, SSE frame assembly.
  - `requests.rs`: the pending link-request cards under
    `state_dir/peer_links/requests/`, their outcomes and the agent notice.
- `server/tests/services_peer_links.rs`: 15 integration tests against a
  loopback fake peer (raw TCP, no network).
- `server/fixtures/peer_links-wire.json`: 16 pinned replies across all ten
  methods.
- `tools/verify-peer_links.mjs`: decodes every pinned sample with that
  method's own schema from the original `WsRpcGroup`.

`Cargo.toml` and `Cargo.lock` are unchanged: only crates already in the
workspace are used (`base64`, `sha2`, `getrandom`, `hex`, `url`, `jiff`,
`uuid`, `serde_json`, `tokio`, `tempfile`).

## Methods and behavior

| Method | Scope | Behavior |
| --- | --- | --- |
| `peerLinks.list` | access:read | Links sorted by label then id, each probed with a 3s budget: `expired`, `unreachable` (with `lastError`) or `reachable`, the peer's label refreshed when it changed. Empty when the beta is off. |
| `peerLinks.names` | orchestration:read | The id-to-label map of the stored links. |
| `peerLinks.link` | access:write | Probes the given urls (`answeringAt` for one, `answeringAs` concurrently for several), refuses a plain-http non-loopback origin, itself, a peer without `linkFence`, a wrong pairing code, a mismatched `expectedEnvironmentId`, and one already linked at another address; then signs in over MCP OAuth, writes the token before the record, and replaces an older token on relink. |
| `peerLinks.unlink` | access:write | Removes the record and token, revokes at the peer best-effort, answers `{removed, endedThere}`. |
| `peerLinks.pairClient` | access:write | The peer's `/api/peer-link/client-pairing`: a minted credential, or a typed refusal (`unreachable`, `refused`). |
| `peerLinks.pairLink` | access:write + mcpClientScopes(access) | The original's `ask`: `disabled`, `unknown_link`, `expired`, `unsupported {link_access, unreachable, version, refused}` or a credential. |
| `peerLinks.threadHistoryPage` | orchestration:read | Relays the peer's history page, renews the link's expiry from `t3-link-expires-at`, records `lastReachedAt` or `lastError`. |
| `peerLinks.threadItem` | orchestration:read | The same for a single item. |
| `peerLinks.subscribeThread` | orchestration:read | Opens the peer's SSE stream, skips unparsable frames and `unknown-event`, ends the stream when the peer closes or goes 75s silent. |
| `peerLinks.answerRequest` | access:write | Answers a pending card: link, use-existing or decline, `not_found`, `load_failed`, `already_answered` and the old-card guard, then writes the outcome and its notice. |

Payloads decode before the scope check, as the original RPC server does.
A bad payload answers `{"_tag":"RpcInvalidPayload","reason":"InvalidPayload",
"method":<tag>,"message":...}`.

## Deliberate differences from the original

- Storage is a JSON file plus a token directory under
  `state_dir/peer_links/`, not the original's `peer_environment_links`
  SQLite table and server secret store. Column semantics, `fenced`
  included, are preserved.
- No HTTP or TLS crate was added. `http` origins go over raw TCP, `https`
  over `curl`, matching `server_misc/http.rs`.
- The beta switch is read from `state_dir/settings.json`
  (`linkedEnvironmentsEnabled`, default off), and this server's own id from
  `state_dir/environment-id`.
- `requests.rs` keeps the pending cards itself. In the original they come
  from the MCP `t3_environment_link` tool, which no Rust service owns yet.

## Commands and results

From `native/rust-rewrite`:

```sh
cargo fmt --all --check                                                 # clean
cargo clippy --locked -p t3-native-server --all-targets -- -D warnings  # no warnings
cargo test --locked -p t3-native-server                                 # 582 passed, 1 ignored
```

Before: 557 passed, 1 ignored. After: 582 passed, 1 ignored, plus the 15
integration tests in `tests/services_peer_links.rs` (25 new unit tests in
`peer_links/`).

Wire shape, with the original contracts:

```sh
cd /home/claude/t3code/packages/contracts
node /home/claude/w3-peer/native/rust-rewrite/tools/verify-peer_links.mjs
# Original TypeScript codecs accepted 15 pinned peer_links samples across
# 10 methods, and 1 invalid-payload sample(s) were shape-checked.
```

Each sample is decoded strictly (`onExcessProperty: "error"`) with that
RPC's own success, stream-element or error schema from `WsRpcGroup`, then
encoded back and required to match. The fixture is regenerated from live
dispatch with `T3_WRITE_PEER_FIXTURE=1`; the test
`the_pinned_wire_fixture_is_what_dispatch_answers` otherwise asserts
dispatch still answers exactly those bytes (timestamps and the fake peer's
random port normalized). It holds no real secret: the only credential-like
string is the made-up `minted-pairing-credential`.

The tests make no network call. `FakePeer` is a raw-TCP loopback server
answering the original's frames: the descriptor, the three OAuth routes,
revoke, client pairing, the thread relay and its SSE stream, with a
configurable route table and a request log.

## Remaining gaps

- No link-request source: `requests.rs` reads and writes the cards, but
  nothing creates one. The MCP `t3_environment_link` tool that does in the
  original is not ported, so `put_pending_card` is a test helper.
- No fence enforcement on the serving side. This is the client half only:
  the routes a peer would expose (`/api/links/thread/*`,
  `/api/peer-link/client-pairing`, the OAuth endpoints) are not served
  here, so two Rust servers cannot yet link to each other.
- `subscribeThread` does not resume after the peer drops: the stream ends
  and the client resubscribes, where the original retries.
- Link expiry is renewed from relay responses only. The original's
  background refresh and its expiry notifications are not ported.
- `list` probes serially with a 3s budget each. The original probes
  concurrently.
- The agent notice in `outcome_notice` builds the text and the
  notification, but nothing delivers either: no agent wake seam exists yet.
- `mcpModeLimitHeader` is read from the descriptor but not sent on relay
  requests, since no MCP mode limit is modelled here.
