# Feature and desktop visual parity

The reference is the fork's `manpreets-code` at `02d727552763da9f5440b9c96271f8152dae2454`, not upstream main. A screen is not complete when it renders; its actions, states, keyboard behavior, and server-side permissions must match. The connection preview is a diagnostic and is not a ported screen.

## Baseline and acceptance

- [baseline-inventory.json](baseline-inventory.json) indexes WebSocket method names, literal HTTP contract paths, renderer routes and provider packages. It is a starting index, not exhaustive: review dynamic routes, auth middleware, streams and cancellations, app IPC, CLI, native OS integrations and behavior not visible in the contracts separately.
- For each behavior, map the original entry point, wire/IPC contract, supported platforms and test fixture to a Rust implementation and an end-to-end test. Backward compatibility includes errors, sequencing, interruptions, reconnect/replay, and permission denials. Do not advertise a capability before its tests pass.
- Check original and native screenshots at matching content, theme, font, zoom, scale and window size. Capture representative dark and light states: onboarding/pairing; empty and populated sidebar; chat composer, streaming, tool approval, errors and long transcripts; diff and terminal; settings, integrations and remote connection; dialogs and command palette. Use the same seeded fixture in both apps and mask only nondeterministic regions such as clocks or cursors.
- Target at least 95% visual similarity **per reference screenshot**, not an average across screens. Pair a screenshot similarity score (for example SSIM >= 0.95, with fixed test settings recorded alongside the images) with human review of layout, typography, color, iconography, focus indicators and interaction states. Never trade usability for a screenshot score.
- Use the original web/mobile clients and a synthetic provider for compatibility testing; preserve platforms and interactions rather than replacing the clients. Validate real integrations separately on approved test accounts. Use seeded or copied, disposable state only; verify data migration and rollback before asking the user to switch.

Regenerate or verify the index from this directory with `python3 tools/inventory.py` or `python3 tools/inventory.py --check`.
