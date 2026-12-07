# ACP transport adapter

This slice supplies a text-only Rust `ProviderAdapter` and `ProviderSession`
over an injected stream. It is not registered by server startup, does not
start a provider executable, and cannot open a project directory or choose an
ambient backend. The generated composer still uses its separate fake adapter.

## Behavior and tests

- Open negotiates the configured ACP generation before sending
  `session/new`. The engine session ID is separate from the ACP wire ID.
- Each session retains one ordered stream with one in-flight prompt. An
  in-process Running event reflects local admission, not remote completion.
- Reply text is bounded and provisional until a correlated successful
  terminal. Stop names the exact in-flight turn and publishes Interrupted
  only after wire confirmation. Unsupported or ambiguous outcomes fail
  without exposing provisional text or peer-controlled error data.
- The adapter does not advertise live text streaming, restart recovery,
  model switching, approvals, tools, or repository operations.
- Duplex acceptance covers ACP V1 and V2 completion, session reuse, stale
  Stop refusal, correlated Stop and fail-closed unsolicited permissions.

Next, connect these confirmed events to the orchestration store in an
isolated run with this adapter, using the actual wire thread ID and no
fabricated native turn ID. Keep live registration and caller-owned
workspaces separate until the boundary can be verified.
