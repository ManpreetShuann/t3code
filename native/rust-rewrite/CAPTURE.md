# Capture the populated launch thread on graphical Linux

This kit packages manually captured windows as reviewable evidence. Use a
dedicated graphical session without real T3 state or provider credentials.
Use the same host, display server, fonts and scale for both applications.

1. Build Electron from a clean worktree at
   `02d727552763da9f5440b9c96271f8152dae2454`. Give it temporary `HOME`,
   `XDG_CONFIG_HOME`, `XDG_DATA_HOME` and `T3CODE_HOME`. Copy the original
   checkout's `scripts/fixtures/desktop-launch/statev2.sqlite` to
   `$T3CODE_HOME/userdata/statev2.sqlite`. Launch with
   `T3CODE_DISABLE_AUTO_UPDATE=true`, following the setup in the original
   `scripts/smoke-desktop-app.ts`. No remote debugger or sandbox-disabling
   option is needed for manual capture. Open **Release launch check**.
2. Build Rust at the clean revision being reviewed. Run
   `python3 tools/export_launch_fixture.py --check` to verify its fixture.
   Follow [README.md](README.md) with a fresh state directory, loopback
   listener, synthetic bootstrap credential and `--test-thread-fixture`.
   Use `--test-thread` on the desktop. To compare the visible composer, add
   `--test-turn-submit` on the disposable server, leave the composer empty
   and do not send a message. Never put credentials in the evidence bundle.
3. Confirm both windows show “Does the release open?” and “The release opens
   and shows this thread.” in that order. Match theme, zoom, window dimensions,
   scroll and focus state; if you cannot match the conditions, don't score
   the pair. Failed launches can be captured separately as diagnostics.

Capture both full client areas, not cropped regions. On an sRGB X11 desktop,
use `xwininfo` to select each client window and determine its ID and size,
then `import -window "$WINDOW_ID" -alpha off -strip -define png:color-type=2 original.png`.
Repeat for `native.png`; on Wayland use the compositor's window capture.
Keep the same frame boundary. Metadata stripping is not color conversion;
convert non-sRGB content correctly first. Do not resize either PNG. Whole
window evidence can be collected separately for title bars.

Put both PNGs and independently filled settings JSON files in one directory.
Each settings file must reflect what you actually captured, not this example:

```json
{
  "platform": "Linux x86_64 (distribution and version)",
  "displayServer": "X11 (window manager and version)",
  "theme": "dark",
  "fonts": ["Actual family and version"],
  "displayScalePercent": 100,
  "zoomPercent": 100,
  "sizePixels": [580, 520],
  "frame": "client-area"
}
```

Install the pinned Python dependencies in [PARITY.md](PARITY.md). From the
native `native/rust-rewrite` directory, set the paths to your two checkouts
and evidence directory and run:

```sh
python3 tools/capture_evidence.py record --side original --checkout "$ELECTRON_ROOT" \
  --image "$BUNDLE/original.png" --environment "$BUNDLE/original-env.json" --out "$BUNDLE/original.json"
python3 tools/capture_evidence.py record --side native --checkout "$RUST_ROOT" \
  --image "$BUNDLE/native.png" --environment "$BUNDLE/native-env.json" --out "$BUNDLE/native.json"
python3 tools/capture_evidence.py pair --original "$BUNDLE/original.json" \
  --native "$BUNDLE/native.json" --out "$BUNDLE/pair.json" > "$BUNDLE/score.json"
```

The tool does not overwrite evidence. Use `--masks` only with the reasons
and budget in [PARITY.md](PARITY.md). Below-threshold valid evidence exits
1 and retains its manifest; invalid inputs exit 2 without writing the
manifest. Independently verify with
`python3 tools/score_capture_manifest.py "$BUNDLE/pair.json"`. A reviewer
must still verify the recorded conditions, contents, and actual build that
produced the screenshot. Only synthetic images exercise this kit's tests;
these are not app screenshots or a visual parity measurement.
