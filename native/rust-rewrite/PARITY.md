# Feature and desktop visual parity

The reference is the fork's `manpreets-code` at `02d727552763da9f5440b9c96271f8152dae2454`, not upstream main. A screen is not complete when it renders; its actions, states, keyboard behavior, and server-side permissions must match. The connection preview is a diagnostic and is not a ported screen.

## Definition of done

- Port the product-owned native desktop and server to Rust. Electron and the
  original TypeScript implementation are reference code, not a hidden runtime.
  Keep documented web/mobile wire compatibility and the existing external
  provider protocols. The Rust application must not need the reference app.
- Reproduce each original supported behavior and UI control, including
  empty, busy, error, disabled, keyboard and assistive states. Track skipped
  or blocked features explicitly; a placeholder is not completion.
- ACP-style providers are first-class. Preserve both registry and custom
  local ACP setup and every original provider flavor's supported features.
  Use the [provider acceptance matrix](PROVIDER-PARITY.md) for protocol,
  behavior and real integration checks. Use the [UI acceptance matrix](UI-PARITY.md)
  for surfaces and input/state evidence.

## Baseline and acceptance

- [baseline-inventory.json](baseline-inventory.json) indexes WebSocket method names, literal HTTP contract paths, renderer routes and provider packages. It is a starting index, not exhaustive: review dynamic routes, auth middleware, streams and cancellations, app IPC, CLI, native OS integrations and behavior not visible in the contracts separately.
- For each behavior, map the original entry point, wire/IPC contract, supported platforms and test fixture to a Rust implementation and an end-to-end test. Backward compatibility includes errors, sequencing, interruptions, reconnect/replay, and permission denials. Do not advertise a capability before its tests pass.
- Check original and native screenshots at matching content, theme, font, zoom, scale and window size. Capture representative dark and light states: onboarding/pairing; empty and populated sidebar; chat composer, streaming, tool approval, errors and long transcripts; diff and terminal; settings, integrations and remote connection; dialogs and command palette. Use the same seeded fixture in both apps and mask only nondeterministic regions such as clocks or cursors.
- Target at least 95% visual similarity **per reference screenshot**, not an average across screens. Pair a screenshot similarity score (for example SSIM >= 0.95, with fixed test settings recorded alongside the images) with human review of layout, typography, color, iconography, focus indicators and interaction states. Never trade usability for a screenshot score.
- Use the original web/mobile clients and a synthetic provider for compatibility testing; preserve platforms and interactions rather than replacing the clients. Validate real integrations separately on approved test accounts. Use seeded or copied, disposable state only; verify data migration and rollback before asking the user to switch.

Regenerate or verify the index from this directory with `python3 tools/inventory.py` or `python3 tools/inventory.py --check`.

## First reference state: populated launch thread

The pinned original branch already includes a disposable SQLite fixture at
`scripts/fixtures/desktop-launch/statev2.sqlite`. The original
`scripts/smoke-desktop-app.ts` shows how to launch Electron with a copy in
a temporary T3 home, disable auto-update, and open “Release launch check”.
Use that same setup for capture. Wait until “The release opens and shows this
thread.” is visible; a screenshot of the setup/error window is not evidence.

The Rust test-thread mode seeds its isolated store with an export of that fixture's
two turn items. Run `python3 tools/export_launch_fixture.py --check` to verify
the JSON and source hash against the checked-in SQLite fixture. The export is
synthetic, not a procedure for importing user databases. See the README for
starting the native server and desktop. Verify both messages and their order
in each app before capturing. This establishes matching transcript content;
the surrounding sidebar, title bar, composer, typography, and window geometry
still need work and must not be hidden or masked to boost the score.

## Scoring a capture pair

Install the pinned tools in a virtual environment:
`python3 -m pip install -r tools/visual-requirements.txt`.
Save original and Rust captures as opaque, untagged sRGB PNGs at their native
dimensions. Record the screen/state, fixture revision, platform, display scale,
fonts, theme, and dimensions. Keep title-bar treatment platform-consistent.

Run `python3 tools/visual_parity.py original.png native.png`. It returns 0 on
a pass, 1 below 0.95, or 2 for invalid inputs. The score is the pixel-weighted
average of per-channel SSIM across fixed 16 × 16 tiles. The location of the
worst tile helps review local defects that a passing overall score can hide.
If necessary, document unavoidable changes such as a blinking caret and use
`--mask x,y,width,height`; masks cannot exceed 1% of a capture. The same
mask is applied to both screenshots. Score each screen and state separately
and retain the screenshots and JSON evidence. This gate alone does not prove
feature or interaction parity.

Test the scorer with `python3 -m unittest discover -s tools -p 'test_*.py'`.
The tests use synthetic image pairs and do not count as application evidence.

### Recording reviewable evidence

Follow [the graphical Linux capture kit](CAPTURE.md) to record each window
separately and assemble a manifest without transcribing revisions or hashes.
For a manually assembled manifest, follow the format below.

Use the manifest scorer for evidence that will be reviewed against the parity
target. Save the files together, then run:

```sh
python3 tools/score_capture_manifest.py captures/pair.json > captures/score.json
```

The exit codes are 0 (metric passed), 1 (metric below threshold), and 2
(invalid evidence). The report retains capture settings, revision and artifact
hashes, masks and score. The bare PNG scorer above is for iteration; by itself
it establishes neither provenance nor a comparable capture environment.

Use this manifest structure for the first reference scene, replacing hashes,
environment and dimensions with what was actually captured. Obtain image hashes
with `sha256sum` and the native revision with `git rev-parse HEAD` in a clean
build checkout. The first scene's fixture hash below is the pinned synthetic
SQLite file, not the hash of the Rust JSON export. Future scenes may use their
own named, versioned synthetic fixture; use matching fixture hashes on both
sides.

```json
{
  "version": 1,
  "scene": "launch-thread-populated",
  "original": {
    "path": "original.png",
    "sha256": "REPLACE_WITH_ORIGINAL_PNG_SHA256",
    "commit": "02d727552763da9f5440b9c96271f8152dae2454",
    "fixtureSha256": "e65f15f89a847a264cf4366cd7bcdc31cef1d5fbfd07707ed497cc0f045357b5",
    "environment": {
      "platform": "Linux x86_64 (record distribution version)",
      "displayServer": "X11 (record compositor if applicable)",
      "theme": "dark",
      "fonts": ["Record font family and version"],
      "displayScalePercent": 100,
      "zoomPercent": 100,
      "sizePixels": [1280, 800],
      "frame": "client-area"
    }
  },
  "native": {
    "path": "native.png",
    "sha256": "REPLACE_WITH_NATIVE_PNG_SHA256",
    "commit": "REPLACE_WITH_NATIVE_COMMIT_SHA",
    "fixtureSha256": "e65f15f89a847a264cf4366cd7bcdc31cef1d5fbfd07707ed497cc0f045357b5",
    "environment": {
      "platform": "Linux x86_64 (record distribution version)",
      "displayServer": "X11 (record compositor if applicable)",
      "theme": "dark",
      "fonts": ["Record font family and version"],
      "displayScalePercent": 100,
      "zoomPercent": 100,
      "sizePixels": [1280, 800],
      "frame": "client-area"
    }
  },
  "masks": []
}
```

If masking a nondeterministic UI element, add a record with `rectangle` as
`[x, y, width, height]` and a nonempty `reason`. Use `whole-window` for both
sides instead if title bars are part of the tested state. Use the same frame
boundary for both applications; a client-area comparison cannot validate title
bars. The scorer checks consistency of these records and that each SHA-256
matches the bytes scored, but it cannot prove a revision or scene was actually
running. Review the capture procedure and original screenshots before marking
a scene complete. In particular, this tool introduces no real captures and
does not change the visual parity status.
