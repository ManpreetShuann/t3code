# `overlay-native-update` — the native update dialogs and update state

Family: NATIVE. Read `_TOKENS.md` first, and `panel-native-menu.md` for the menu
items that open these dialogs.

## Originals read

- `apps/desktop/src/window/DesktopApplicationMenu.ts:72-169` (every dialog)
- `apps/desktop/src/updates/DesktopUpdates.ts` (1540 lines; state machine,
  disabled reasons, channel policy)
- `apps/desktop/src/electron/ElectronUpdater.ts` (325 lines; the
  electron-updater wrapper)
- `apps/desktop/src/ipc/methods/updates.ts` (68 lines)
- `packages/contracts/src/ipc.ts:96-382` (`DesktopUpdateStatus`,
  `DesktopUpdateState`, `DesktopUpdateReleaseNote`, the two result shapes)

These are **OS message boxes**, not web dialogs: no tokens, no layout to port,
but the text, button order and default button are parity-visible, and the state
model behind them drives Settings → About too.

## The update state

`DesktopUpdateState`:

| Field | Notes |
| --- | --- |
| `enabled` | false whenever a disabled reason applies |
| `status` | `disabled` \| `idle` \| `checking` \| `up-to-date` \| `available` \| `downloading` \| `downloaded` \| `error` |
| `channel` | `latest` \| `nightly` |
| `currentVersion` | |
| `hostArch`, `appArch` | `arm64` \| `x64` \| `other` |
| `runningUnderArm64Translation` | an Intel build on an Apple-silicon host |
| `availableVersion`, `downloadedVersion` | nullable |
| `releaseNotes[]` | `{version, items, totalItems, releasedAt?, intro?, stats?, footer?}` |
| `omittedReleaseCount` | |
| `downloadPercent` | nullable |
| `checkedAt`, `message` | nullable |
| `errorContext` | `check` \| `download` \| `install`, nullable |
| `canRetry` | |
| `notAppliedVersion?` | a version that was downloaded and installed but is not running |
| `channelBlockedByPolicy?` | always `true` when present |
| `trackMismatch?` | `{buildChannel}` |

Statuses map one-to-one onto electron-updater's events:
`checking-for-update`, `update-available`, `update-not-available`, `error`,
`download-progress`, `update-downloaded`.

## The dialogs

All six are `showMessageBox` calls from the menu's "Check for Updates..." item.
Buttons are listed left to right as given; `defaultId` and `cancelId` are stated
where set.

### Updates unavailable (checked before anything else)

Shown when a disabled reason applies. The check is **not** run, and the window
is **not** activated.

- type `info`
- title **"Updates unavailable"**
- message **"Automatic updates are not available right now."**
- detail: the disabled reason itself, one of
  - the managed policy's own message, or
    **"Updates are turned off on this machine."** when the policy is `off`
  - **"Automatic updates are not available because no update feed is configured."**
  - **"Automatic updates are only available in packaged production builds."**
  - **"Automatic updates are disabled by the T3CODE_DISABLE_AUTO_UPDATE setting."**
  - **"Automatic updates on Linux require the AppImage or the .deb package."**
  - the nightly-policy message: the policy's own text, or **"Nightly updates are
    turned off on this machine."**, followed by **" Switch to the stable channel
    to keep getting updates."**
- buttons: **"OK"**

It also logs `manual update check requested, but updates are disabled` with the
reason.

Otherwise the window is **activated first**, then the check runs. The comment
gives the reason: *"Opening a window before backend confirmation can strand it on
failed auth bootstrap."*

### Up to date

- type `info`
- title **"You're up to date!"**
- message **"T3 Code {version} is currently the newest version available."**
- buttons: **"OK"**

### Update available

- type `info`
- title **"Update available"**
- message **"T3 Code {version} is available."**, or
  **"A new version of T3 Code is available."** when the version is null
- detail **"You're running T3 Code {currentVersion}."**
- buttons: **"Download"** (context: *button, downloads an app update*),
  **"Later"**; `defaultId` 0, `cancelId` 1
- pressing Download starts the download and the dialog closes; there is no
  progress dialog

### Update downloading

- type `info`
- title **"Update downloading"**
- message **"T3 Code {version} is already downloading."**, or
  **"A new version of T3 Code is already downloading."** when the version is null
- buttons: **"OK"**

A second check during a download reports, and never restarts, the download.

### Update ready

- type `info`
- title **"Update ready"**
- message **"T3 Code {version} is ready to install."**, or
  **"A new version of T3 Code is ready to install."** when there is no version;
  the version is `downloadedVersion`, falling back to `availableVersion`
- detail **"T3 Code will restart to install it. Any running tasks will be
  interrupted."**
- buttons: **"Restart"** (context: *button, restarts the app*), **"Later"**;
  `defaultId` 0, `cancelId` 1
- Restart installs; Later leaves the downloaded build in place

The warning about interrupted tasks is the whole reason this is a question and
not an automatic restart.

### Update check failed

- type **`warning`** (the only non-info dialog)
- title **"Update check failed"**
- message **"Could not check for updates."**
- detail: the track-mismatch text when `trackMismatch` is set, else the state's
  own `message`, else **"An unknown error occurred. Please try again later."**
- buttons: **"OK"**

The track-mismatch detail, verbatim:

> **"This {build} build can't update from the {saved} track on its own. Switch
> the update track back to {build}, or use Review beside Update track to retry
> the switch to {saved}."**

`{build}` and `{saved}` are **"Nightly"** or **"Stable"** (i18n context: *release
track*). The comment behind it: without a release floor, a build on a different
track than its saved one never offers anything, and a track the policy blocks is
never named as the one to switch to.

## Rules a port has to keep

- **A nightly install is never moved to stable silently.** The comment states it:
  *"moving it silently would be a downgrade nobody asked for, and checking
  nightly would break the policy."* So a nightly channel without
  `policy.allowNightly` becomes a disabled reason, with
  `channelBlockedByPolicy: true` on the state, not an automatic channel switch.
- **An install targets exactly the build that was downloaded.** The IPC install
  payload is an optional version, and the comment says *"A version installs only
  that downloaded build, never one that replaced it."* With a version it goes
  through `installPrepared(expectedVersion)`, which can refuse.
- **`notAppliedVersion`** records a version that was installed but is not
  running, read at startup; its install record is removed once it is absent.
  Surfacing it is what stops an endless "update ready" loop.
- **An Intel build on an Apple-silicon host** is detected
  (`hostArch === "arm64" && appArch === "x64"`) and reported through
  `runningUnderArm64Translation`, so the UI can offer the native build.
- Every updater event handler wraps failures in a
  `DesktopUpdateEventHandlingError` naming the event
  (`update-available`, `download-progress`, `update-downloaded`), so a bad feed
  payload does not take the app down.

## IPC

| Channel | Payload | Result |
| --- | --- | --- |
| `getState` | void | `DesktopUpdateState` |
| `setChannel` | `{channel, minimumVersion?}` | `DesktopUpdateState` |
| `download` | void | `{accepted, completed, state}` |
| `install` | `string \| undefined` | `{accepted, completed, state}` |
| `check` | void | `{checked, state}` |

State changes are pushed to the renderer with `emitState`, so Settings → About
follows a download started from the menu without polling.

`check` takes an origin string: `"menu"` from the application menu, `"web-ui"`
from the renderer.

## `ElectronUpdater` surface

The thin wrapper the state machine drives: `setFeedURL`, `setAutoDownload`,
`setAutoInstallOnAppQuit`, `setChannel`, `setAllowPrerelease`, `allowDowngrade` /
`setAllowDowngrade`, `setFullChangelog`, `setDisableDifferentialDownload`,
`checkForUpdates`, `downloadUpdate`, `quitAndInstall({isSilent, isForceRunAfter})`,
and `on(event, handler)`.

Its three errors are `ElectronUpdaterCheckForUpdatesError`,
`ElectronUpdaterDownloadUpdateError` and `ElectronUpdaterQuitAndInstallError`,
unioned as `ElectronUpdaterError`, so each phase's failure is distinguishable —
which is what `errorContext` (`check` | `download` | `install`) reports to the UI.

## Checklist

1. With updates disabled, "Check for Updates..." opens the "Updates unavailable"
   box with the specific reason as its detail, and no network check runs.
2. With updates available, the window is brought forward **before** the dialog
   appears.
3. "Update available" defaults to Download and cancels to Later, in that button
   order.
4. "Update ready" says the app will restart and that running tasks will be
   interrupted, and defaults to Restart.
5. A check during a download says it is already downloading and does not restart
   it.
6. A failed check is a **warning** box, not an info one.
7. A nightly build with nightly blocked by policy reports the policy message plus
   the "Switch to the stable channel" sentence, and the channel is not changed.
8. A track mismatch names the build's own track as the one to switch back to, and
   never a track the policy blocks.
9. Every version is written as "T3 Code {version}", and the null-version
   fallbacks read as "A new version of T3 Code …".
10. An install asked for a specific version refuses when a different build has
    replaced it.
11. A download started from the menu updates Settings → About without the page
    polling.
12. An Intel build on an arm64 host reports it in the state rather than silently
    updating to another Intel build.
