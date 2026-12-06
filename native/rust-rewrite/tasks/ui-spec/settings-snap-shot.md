# settings-snap-shot

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.snap-shot.tsx` (11) → `SnapShotSettings`
- `apps/web/src/components/settings/SnapShotSettings.tsx` (601)
- `apps/web/src/components/settings/SnapShotSettings.logic.ts` (every status
  sentence lives here)
- `apps/web/src/components/settings/SnapShotSetupDialog.tsx`,
  `SnapShotSetupDialog.logic.ts`, `useSnapShotShortcutRecorder.tsx`
- `apps/web/src/components/settings/settingsSearch.ts` (6 rows)

Route path: `/settings/snap-shot`. Nav label "SnapShots". Desktop-only: without
the desktop bridge every control is wrapped in a `SettingsUnavailableGroup`
(settings.md) carrying "Update the desktop app to use snapshots." when a bridge
object exists but is too old, otherwise "Only available in the desktop app."

## Layout

```
SettingsPageContainer
└ SettingsSection id="snap-shot" title "SnapShots"
  └ SettingsUnavailableGroup message=<bridge message | none>
    ├ SnapShots              (snap-shot-enabled)        always
    ├ Include app text       (snap-shot-accessibility)  enabled + available
    ├ Capture shortcut       (snap-shot-shortcut)       enabled + available
    ├ Capture sound          (snap-shot-sound)          enabled + available
    ├ Capture flash          (snap-shot-flash)          enabled + available
    └ Capture animations     (snap-shot-animations)     enabled + available
SnapShotSetupDialog  (separate overlay, when the wizard is open)
```

Every row anchors to `#snap-shot-enabled`. Rows use the shared `SettingsRow`,
including its third slot, `status` — a small line under the description that
carries the platform's current state (see settings.md for its type).

## Rows

### SnapShots — `snap-shot-enabled`
Description comes from `snapShotDescription(state)`:
- picker-backed portal desktop: "Automatic capture isn't available here. Choose a
  window instead."
- otherwise: "Capture a window and attach it to your current draft."

Status line, in priority order: "Updating capture settings…" while a save runs
outside the wizard; `"<error title>. <error message>"` after a refresh failure;
else `snapShotStatus(state, enabled)`:

| condition | status |
| --- | --- |
| no state yet | Checking snapshots… |
| unsupported | the platform's own message, else "Not supported on this platform." |
| not enabled | Turn this on to set up snapshots. |
| otherwise | `snapShotSetupSummary` (below) |

`snapShotSetupSummary`: "Capture needs attention" · "Check capture access in
setup" · "Install the capture helper to continue" · "Set up active-window
snapshots" · "Manual capture only. You'll choose a window each time" · "Enable
capture to continue" · "Connecting your shortcut…" (hyprland) · "Waiting for
shortcut permission" · "Ready to capture" · "Use your shortcut from another app"
· "Shortcut saved" · "Finish shortcut setup".

Control: optionally an `xs outline` button whose label is
`snapShotSetupButtonLabel(state)` — "Continue setup", "Manage capture" or
`Set up <desktop> capture` — shown while snapshots are on but setup is
incomplete; then a `Switch`, `aria-label` "Enable snapshots", disabled while
capture is unavailable or a save is in flight. Turning it on opens the setup
wizard unless the platform already reports window capture; turning it off writes
`snapShotEnabled: false` straight away. The switch also reads as on while the
wizard is open.

### Include app text — `snap-shot-accessibility`
Description "Include text and controls when the app makes them available."
Status and the disabled state both come from
`snapShotAccessibilityUnavailableMessage(state)` → "This desktop only provides a
screenshot." on a screenshot-only portal backend. `Switch`, `aria-label`
"Include app text in snapshots". Turning it on first calls
`requestSnapShotPermissions(true)`; a failure raises "Couldn't allow app text
capture".

### Capture shortcut — `snap-shot-shortcut`
Description: "Choose a window to capture from any app." on a picker backend,
otherwise "Capture the window you're using without switching apps."
Status: `snapShotShortcutStatus(state)` — the platform's shortcut message, or
"Approve the shortcut permission prompt to continue.", or "Shortcut saved."

Control, two shapes:

- **Managed by the desktop** — an `xs outline` button **"Change shortcut"**
  opening the wizard at its shortcut step.
- **Recorded inline** — the shortcut recorder input (`useSnapShotShortcutRecorder`,
  modifier pairs allowed unless the backend is a portal), then:
  - while the candidate differs from the saved shortcut: an `xs` **"Save"**
    button (label "Saving…" while busy, disabled until the check passes) and an
    `xs ghost` **"Cancel"** that stops recording and restores the saved
    shortcut;
  - otherwise, on a retryable portal backend with a non-modifier-pair shortcut,
    an `xs ghost` **"Shortcut permissions"** button.

  Recorder hint line, in order: "Press your shortcut. Esc cancels." while
  recording · `T3 Code already uses this for "<command>".` on a keybinding
  conflict · "Checking shortcut…" · "Ready to save." · the availability message
  · "Try a shortcut such as Ctrl+Shift+2." · "Could not check this shortcut." on
  a failed check.

### Capture sound — `snap-shot-sound`
Description "Choose the sound played when capture starts." Control: a small
`SelectButton` menu trigger, auto width (`w-auto min-w-0`), `aria-label`
`Snapshot sound: <current label>`. Trigger text: **"Off"** (translator context
"snapshot sound turned off"), or **"Whoosh"** followed by **"(Default)"** in
`--muted-foreground`, or **"Click"** (context "name of a camera-shutter sound").

Popup (end-aligned) is a radio group of three:
- "Off"
- "Whoosh (Default)" — paired on one row with a play button, `aria-label` "Play
  Whoosh", which previews the sound without closing the menu
- "Click" — paired the same way with `aria-label` "Play Click"

The two paired rows share a row class that puts the radio item and its play
button side by side; the play buttons show a `PlayIcon` only.

### Capture flash — `snap-shot-flash`
Description "Show a gentle cue on the captured window." Status and disabled
state from `snapShotFeedbackUnavailableMessage(state)`: "Capture effects aren't
available on this desktop." · "Install or update the capture helper to enable
effects." · "Capture effects aren't available on Niri." · "Update the GNOME
extension, then sign out and back in to enable effects." · "Finish extension
setup to enable effects." `Switch`, `aria-label` "Flash captured window".

### Capture animations — `snap-shot-animations`
Description "Animate captured windows into your draft." Same status/disabled
source as flash. `Switch`, `aria-label` "Animate snapshots".

## States

- **No desktop bridge** — the unavailable group's message, controls inert.
- **Checking** — status "Checking snapshots…".
- **Unsupported platform** — the platform message or "Not supported on this
  platform."
- **Off** — only the first row shows; status "Turn this on to set up snapshots."
- **On, setup incomplete** — the setup button beside the switch, with the
  matching summary status.
- **On, ready** — all six rows, status "Ready to capture".
- **Saving** — "Updating capture settings…" / "Saving…", controls disabled.
- **Recording a shortcut** — the recorder's hint replaces the status.
- **Effects unavailable** — flash and animations show their reason and go inert.
- **Errors** — toasts/status lines titled "Couldn't check capture setup",
  "Couldn't open shortcut permissions", "Couldn't complete capture setup",
  "Couldn't save capture settings", "Couldn't allow app text capture", "Couldn't
  verify capture access", "Couldn't close capture setup".

## Data

- Platform state comes from the desktop bridge: a capture-state read refreshed
  after every write, plus `checkSnapShotShortcut(shortcut)`,
  `requestSnapShotPermissions(include)` and the setup/verify/close wizard calls.
  Fields read from the state: `mode` ("portal" or native), `linuxBackend`
  ("picker", "hyprland", "gnome-extension", "kde", "niri", …), `windows`,
  `message`, `shortcutLabel`, `shortcutMessage`, `shortcutPending`,
  `shortcutVerified`, `shortcutCanRetry`, `linuxFeedbackAvailable`,
  `hyprlandHelper.status`, `kdeHelper.status`.
- Client settings written through `updateClientSettings`: `snapShotEnabled`,
  `snapShotIncludeAccessibility`, `snapShotShortcut`, the sound patch from
  `snapShotSoundPatch(selection)`, `snapShotFlash`, `snapShotAnimations`.
- Keybindings are read to detect a conflict
  (`snapShotKeybindingConflict(shortcut, keybindings)`).
- A setup resume marker is cleared on close (`clearSnapShotSetupResume()`).

## Checklist

1. One section titled "SnapShots" with up to six rows, all anchored to the same
   id.
2. Off, only the first row shows; turning it on reveals the other five.
3. Each row can show a third line of status under its description.
4. The first row's status wording matches the platform state table exactly.
5. The setup button appears beside the switch only while setup is incomplete,
   with one of its three labels.
6. The shortcut row shows a recorder input, and Save/Cancel only once the
   shortcut changes.
7. "Change shortcut" replaces the recorder when the desktop manages it.
8. Sound trigger shows "Whoosh" with "(Default)" in muted text.
9. The sound menu's Whoosh and Click rows each carry a play button that does not
   close the menu.
10. Flash and animations go inert with an explanatory status when the desktop
    cannot do effects.
11. Without the desktop app the whole group is inert with the right of the two
    messages.
