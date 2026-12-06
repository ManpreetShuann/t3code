# settings-about

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.about.tsx` → `AboutSettingsPanel`
- `apps/web/src/components/settings/SettingsPanels.tsx` lines 180–487
  (`AboutVersionSection`) and 2486–2569 (`AboutSettingsPanel`)
- `apps/web/src/components/settings/AboutVersionTitle.tsx` (53)
- `apps/web/src/components/settings/MobileAppSettingsRow.tsx` (73)
- `apps/web/src/components/settings/CliCommandSettingsRow.tsx`
- `apps/web/src/components/settings/UpdateTrackSwitchDialog.tsx`,
  `updateTrackSwitch.logic.ts`
- `apps/web/src/components/sidebar/updateEverything.logic.ts` (track labels)

Route path: `/settings/about`. **Device-only** — no scope sentence. The nav keeps
this row highlighted while `/settings/open-source-licenses` is open.

## Component tree

```
SettingsPageContainer
├ SettingsSection id="about"  "App"
│   ├ SettingsRow "Organization"        (only under a managed policy)
│   ├ AboutVersionSection               (desktop app or hosted channel)
│   │   ├ SettingsRow "Version"         #app-version
│   │   ├ SettingsRow "Update track"    #update-track
│   │   └ CliCommandSettingsRow "t3 command"  #cli-command  (desktop only)
│   │   (plain web build instead: one "Version" row, description
│   │    "Current version of the application.")
│   ├ SettingsRow "Mobile app"          #mobile-app
│   └ SettingsRow "Welcome page"        #welcome-page   (only with a primary environment)
└ SettingsSection id="legal"  "Legal"
    ├ SettingsRow "Privacy policy"      #privacy-policy
    └ SettingsRow "Open source licenses" #open-source-licenses
```

## Rows

**Organization** — title **"Organization"**. Description: "This environment is
managed by `<organization>`. Some settings and features follow its policy."
Control: an `outline sm` button **"Get help"** opening the policy's support URL
in a new tab, or nothing when the policy carries no URL.

**Version** — title is a composite: the word **"Version"** then, 8px later and
baseline-aligned, the version string as 11px medium monospace inside an inline
button (`tone="muted"`), `aria-label` "Copy version `<version>`", tooltip "Copy
version". Pressing it copies the version; a clipboard failure raises an error
toast titled "Could not copy version". Clipboard problems use the messages
"Clipboard API is unavailable while copying version." and "Failed to copy version
to the clipboard."

Control: an `outline sm` button whose label is the update action:

| State | Label |
| --- | --- |
| an update can be downloaded | "Download" |
| a download is ready | "Install" |
| checking | "Checking…" |
| downloading | "Downloading…" |
| current and on its track | "Up to Date" |
| otherwise | "Check for Updates" |

A state-specific tooltip is attached when the updater supplies one. The button is
disabled while a check is impossible or an action is already running.

Description: "Update available." when an action is pending, otherwise the
updater's disabled reason, otherwise "Current version of the application."
A managed policy that forbids updates makes the whole row inert with "Managed by
`<organization>`."

Pressing **Install** first asks for confirmation through the desktop dialog
(initial focus on confirm) and reports failures as stacked error toasts: "Could
not confirm update" ("Update confirmation failed." as fallback body), "Could not
install update" ("Install failed."), "Update check failed." for a failed check. A
check also kicks off a provider-update check.

**Update track** — desktop build: Select `size="sm"`, width 100% / 160px
(`sm:w-40`), `aria-label` "Update track", options **"Stable"** (`latest`) and
**"Nightly"**. Picking a different track opens `UpdateTrackSwitchDialog` rather
than writing immediately; the trigger is disabled while a switch or an
update run is in flight. Descriptions:

- nightly forbidden by policy, currently on nightly: "`<policy sentence>` Nightly
  builds are not available; switch to Stable to keep getting updates."
- nightly forbidden, not on nightly: "`<policy sentence>` Nightly builds are not
  available."
- some machines still on the other track: "`<n>` machine still runs `<track>`." /
  "`<n>` machines still run `<track>`.", followed by an `xs link` button
  **"Review"** (disabled while an update run is active) that opens the switch
  dialog.
- otherwise: "Switches this app and every connected machine whose database the
  target release supports."

Hosted web build: the same row with options **"Latest"** and **"Nightly"**,
description "Switches the hosted app release channel."; picking one navigates the
browser to the channel URL. The Nightly item is disabled when policy forbids it
and the app is not already on nightly.

**t3 command** — desktop only, and hidden entirely when the bridge reports the
command is unsupported. Control: up to two `outline sm` buttons, 8px apart —
**"Add to PATH"** (only when a PATH setup is available and not yet applied) and
**"Install"** / **"Remove"** (the latter when already installed). Both are
disabled while busy; Install is also disabled when another `t3` shadows it.
Descriptions, in precedence order:

1. "Another t3 at `<path>` runs first in a new terminal. Remove it to use T3
   Code's."
2. "Run T3 Code's CLI as `t3` from any terminal." (not installed)
3. "Installed at `<path>`. Open a new terminal to use it." (on PATH)
4. "Installed at `<path>` and added to PATH in `<file>`. Open a new terminal to
   use it."
5. "Installed at `<path>`, which is not on your PATH yet."
6. "Installed at `<path>`, which is not on your PATH yet. Add its folder to your
   PATH to run `t3`."

Failures raise stacked error toasts with the action's own title and
"Something went wrong." as the fallback body.

**Mobile app** — description "Connect to your server from your phone or tablet."
Control: two `outline sm` popover triggers, 8px apart, one per store, each with
the store's icon and label (App Store and Google Play). The popover is
end-aligned and holds, centred with 12px gaps: the store name as its title, the
line **"Scan with your phone camera."** (12px `--muted-foreground`), a 128px QR
code (error level M, 1-module margin) on a white 8px-radius 6px-padded plate
with `title` "`<store>` link", and an `outline sm` button "Open `<store>`"
opening the store URL in a new tab.

**Welcome page** — rendered only when a primary environment exists. Description:
"See your agents, import projects, and set up your phone." Control: `outline sm`
button **"Open"** linking to `/welcome`.

**Privacy policy** — description "How we handle your data."; `outline sm` button
**"View policy"** opening the privacy URL in a new tab.

**Open source licenses** — description "Notices for dependencies, assets, and
optional tools used by T3 Code."; `outline sm` button **"View licenses"** linking
to `/settings/open-source-licenses`.

## States

- **Plain web build** (no desktop bridge, no hosted channel): the App section has
  only "Version" (static description), "Mobile app" and, conditionally, "Welcome
  page". No update button row, no track row, no t3 row.
- **Managed policy:** the Organization row appears; update rows go inert with the
  managed tooltip; the Nightly option may be disabled.
- **Update lifecycle:** none → checking → available (Download) → downloading →
  downloaded (Install) → up to date, each with its own button label and
  description, plus the error toasts listed above.
- **Track switch pending:** track select disabled, "Review" link disabled.
- **t3 command busy:** both buttons disabled.
- **No primary environment:** the Welcome row is absent.

## Interactions and keyboard

- The version string is a button: `Enter`/`Space` copies.
- Update button runs check / download / install, with a native confirm before an
  install.
- Store popovers open on click and close on `Esc` or outside press.
- Links inside buttons navigate within the settings modal (`/welcome` leaves it).

## Data

No settings keys. This page talks to the desktop bridge and app state:

- `useDesktopUpdateState()` — channel, status, available and downloaded versions
- `window.desktopBridge.checkForUpdate()`, `downloadLocalUpdate`,
  `installDesktopUpdate`, `ensureLocalApi().dialogs.confirm`
- `useCheckProviderUpdates()` — fired alongside a manual check
- `desktopCliCommandStateAtom` + `refreshDesktopCliCommandState` — supported,
  installedPath, onPath, shadowedBy, pathSetup
- `usePrimaryManagedPolicy()` — organization, support URL, `limits.updates`
- `useEnvironments()` + `environmentSessionStatesAtom` — to count machines still
  on the other track (`canUpdateServer`, `awaitsTrackSwitch`)
- `APP_VERSION`, `HOSTED_APP_CHANNEL` from branding

## Checklist

1. Two sections, "App" then "Legal".
2. "Version" title shows the word plus the version in 11px monospace, as a
   copyable inline button with a "Copy version" tooltip.
3. Update button label matches the state table exactly, including the capital
   letters in "Up to Date" and "Check for Updates".
4. Update track options read "Stable" / "Nightly" on desktop and "Latest" /
   "Nightly" on the hosted build.
5. The unswitched-machines description pluralises and ends with a "Review" link
   button.
6. "t3 command" row is desktop-only and hidden when unsupported; its description
   matches the six-way precedence.
7. Mobile app row shows two outline buttons with store icons; the popover holds a
   128px QR on a white plate and an "Open `<store>`" button.
8. "Welcome page" row only with a primary environment, button labelled "Open".
9. Legal rows use "View policy" and "View licenses".
10. Organization row appears only under a managed policy, with "Get help" when a
    support URL exists.
11. No scope sentence on this page.
