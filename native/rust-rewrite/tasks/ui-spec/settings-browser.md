# settings-browser

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.browser.tsx` (6) → `BrowserSettingsPanel`
  (exported from `IntegrationsSettings.tsx`). The old `/settings/integrations`
  route is a stub; `_chat.settings.tsx` redirects it here.
- `apps/web/src/components/settings/IntegrationsSettings.tsx` (1724), lines
  144–860 and 1093–1724
- `apps/web/src/components/settings/AdvancedSettings.tsx`,
  `settingsLayout.tsx` (`SettingsUnavailableGroup`), `BrowserImportWizard.tsx`
- `apps/web/src/components/settings/settingsSearch.ts` (12 rows)

Route path: `/settings/browser`. Nav label "Browser".

## Layout

```
SettingsPageContainer                              (max-w 896, gap 32)
├ SettingsSection id="browser-agent-access" title "Agent access"
│   └ Agent browser access                 (agent-browser-access, project-defaults)
├ SettingsSection id="browser" title "Browsing"
│   ├ SettingsUnavailableGroup (desktop-only)
│   │   ├ Browser profiles                 (browser-profiles)
│   │   ├ Open links in                    (browser-link-target)
│   │   └ Auto-show floating preview       (browser-auto-show-floating-preview)
│   ├ Search engine                        (browser-search-engine)   always live
│   └ AdvancedSettings (viewport, zoom, appearance ids)
│       └ SettingsUnavailableGroup (desktop-only)
│           ├ Default browser viewport     (browser-default-viewport)
│           ├ Default browser zoom         (browser-default-zoom)
│           └ Default browser appearance   (browser-default-appearance)
└ SettingsSection id="browser-recordings" title "Recordings"
    └ SettingsUnavailableGroup (desktop-only)
        ├ Browser recording frame rate     (browser-recording-frame-rate)
        ├ Show key presses in recordings   (browser-recording-key-presses)
        └ Show mouse presses in recordings (browser-recording-mouse-presses)
```

Outside the desktop app every group above is wrapped in a
`SettingsUnavailableGroup` carrying **"Only available in the desktop app."** and
its controls are disabled. The search-engine row is deliberately left live,
because web clients search from server-run browser tabs too.

## Rows

### Agent browser access — `agent-browser-access`
Project-default row. Description: "Allow agents in this project to use the
shared browser. Applies when the agent session next starts." in a project scope,
otherwise "Allow agents to use the shared browser. Projects can override it."
Control: `Switch`, `aria-label` "Agent browser access". Reset `aria-label`
"Reset default browser access to default".

### Browser profiles — `browser-profiles`
Description: "Profiles separate cookies and logins. Incognito data is cleared
when the app closes."

Control: an `sm outline` menu trigger with a plus icon labelled **"Add
profile"**, disabled while profile writes are blocked or an import runs. Items:
**"Blank profile"** (disabled until settings hydrate or at the profile limit,
creating a profile named **"New profile"**), then one item per importable
browser source; with no connection the item is replaced by a disabled **"Connect
to an environment to import cookies"**. Opening the menu triggers the source
scan.

Below the row, one line per profile: an 8px-gap flex holding an `sm` rename
input (`aria-label` `Rename <name>`), a **"Default"** `Badge` on the default
profile (translator context "default browser profile badge"), and a 24px
`icon-xs ghost-muted` ⋯ button (`aria-label` `<name> options`). Its menu:
- **"Set as default"**
- **"Clear cookies and cache"**
- **"Remove profile and data"** (destructive)
- without a connection, a separator and a disabled item reading "Connect to an
  environment to clear profile data" or "Checking environments…"

**Clear dialog** — title `Clear “<name>”’s cookies and cache?` (curly quotes and
apostrophe), body "You are signed out of its sites. Server browser tabs open in
this profile close now.", buttons `outline` **"Cancel"** and `destructive`
**"Clear data"**. Toasts: `Cleared <name>'s cookies and cache` on success;
`Could not clear <name>'s data` on failure, with "You're not connected to a
server yet." when offline.

**Remove dialog** — title `Remove “<name>”?`, body "Its cookies and logins are
deleted. Desktop tabs already open in this profile stay open until you close
them; server browser tabs close now."; an `aria-live="polite"` 14px
`--destructive` line for an error ("Profile data could not be deleted. Try
again." / "Connect to an environment before removing this profile."), and when
removal is unavailable a 14px muted line "Connect to an environment to remove
this profile and its data." Buttons: `outline` **"Cancel"** and `destructive`
**"Remove profile"** (label "Removing…" while in flight).

Importing opens `BrowserImportWizard` with the source, the destination
environment's name and the list of target profiles. On macOS the panel can also
raise the toast "Could not open System Settings" with "Open Privacy & Security →
Full Disk Access manually."

### Open links in — `browser-link-target`
Device preference. Description: "Where links in the chat and terminal open. Hold
⌘ or Ctrl while clicking a link to open it in your default browser either way."
Control: a small `Select`, full width stacked / 160px (`sm:w-40`), `aria-label`
"Open links in". Options: `system` → **"Your default browser"**, `app` →
**"T3 Code"** (an untranslated product name). Reset `aria-label` "Reset link
target to default".

### Auto-show floating preview — `browser-auto-show-floating-preview`
Device preference. Description: "Show the floating preview when an agent opens a
browser or device unless the agent says otherwise, and when you close the right
panel." Control: `Switch`, `aria-label` "Auto-show floating preview". Reset
`aria-label` "Reset auto-show floating preview to default".

### Search engine — `browser-search-engine`
Description: "What the address bar searches when you type something that isn't a
URL." Control: a small `Select`, 160px from 640px up, `aria-label` "Search
engine". Options: DuckDuckGo, Google, Bing, Brave Search, Kagi, Ecosia, and
**"Custom"** (context "custom search engine"). Reset `aria-label` "Reset search
engine to default".

Choosing Custom reveals a second row titled **"Custom search URL"**, description
"Use %s where the search terms go." — or, while the URL is not yet valid, "Enter
an http or https URL containing %s. Searches use DuckDuckGo until then." The
control is a text input, `aria-label` "Custom search URL", placeholder
`https://example.com/search?q=%s`.

### Default browser viewport — `browser-default-viewport`
Device preference. Description: "Tab size for you and agents. Fill fits the
panel; other sizes show the device toolbar." Control: a small `Select`,
`aria-label` "Default browser viewport", whose label is **"Fill panel"**,
**"Responsive"**, or a preset's own label (from `PREVIEW_VIEWPORT_PRESETS`).
Beyond "Fill panel" the row also shows two number inputs — `aria-label` "Default
viewport width" and "Default viewport height", integers within
`PREVIEW_VIEWPORT_MIN_DIMENSION`…`MAX_DIMENSION` — and a rotate button whose
`aria-label` flips between **"Rotate to landscape"** and **"Rotate to
portrait"** (it swaps width and height). Reset `aria-label` "Reset default
browser viewport to default".

### Default browser zoom — `browser-default-zoom`
Device preference. Description: "Page zoom applied to new browser tabs."
Control: a small `Select`, 160px from 640px up, `aria-label` "Default browser
zoom", listing `PREVIEW_ZOOM_LEVELS` through `zoomLabel` (percentages). Reset
`aria-label` "Reset default browser zoom to default".

### Default browser appearance — `browser-default-appearance`
Device preference. Description: "The color scheme pages are told to prefer.
System follows your OS setting." Control: a small `Select`, `aria-label`
"Default browser appearance", options **"System"** (context "appearance follows
the system"), **"Light"**, **"Dark"** (both context "appearance"). Reset
`aria-label` "Reset default browser appearance to default".

### Browser recording frame rate — `browser-recording-frame-rate`
Device preference. Description: "Maximum recording rate. 30 fps saves CPU and
storage; 60 fps is smoother." Control: a small `Select`, 160px from 640px up,
`aria-label` "Browser recording frame rate", each option rendered as `<rate>
fps` from `BROWSER_RECORDING_FRAME_RATES`. Reset `aria-label` "Reset browser
recording frame rate to default".

### Show key presses in recordings — `browser-recording-key-presses`
Device preference. Description: "Show pressed keys and shortcuts in new
recordings. Password fields are excluded." `Switch`, `aria-label` "Show key
presses in recordings".

### Show mouse presses in recordings — `browser-recording-mouse-presses`
Device preference. Description: "Highlight mouse presses and held buttons in new
recordings." `Switch`, `aria-label` "Show mouse presses in recordings".

## States

- **Web build** — three groups inert with "Only available in the desktop app.";
  the search-engine row stays usable.
- **Advanced collapsed / expanded** — viewport, zoom and appearance are hidden
  until the disclosure opens, or until settings search targets one of their ids.
- **Custom search engine** — the extra URL row, with its two descriptions
  (valid / not yet valid).
- **Viewport = Fill panel** — no dimension inputs and no rotate button.
- **Profiles**: none / several / at the limit (Blank profile disabled) /
  no connection (import and clear items disabled with their own wording) /
  environments still being checked / an import in flight / a removal in flight.
- **Project scope** — the agent-access row's first description.

## Data

Client/device settings written through the scoped update hook:
`browserDefaultZoomFactor`, `browserRecordingFrameRate`,
`browserRecordingShowKeyPresses`, `browserRecordingShowMousePresses`,
`browserLinkTarget`, `browserSearchEngine`, `browserCustomSearchUrl`,
`browserDefaultViewport` (a tagged value: `fill`, a preset id, or width/height),
`browserDefaultAppearance`, `browserAutoShowFloatingPreview`, the agent
browser-access default, and the browser-profile list (create, rename, set
default, remove). Profile data operations (clear, remove, import) and the
browser-source scan are server calls on the connected environment, so they are
disabled while offline. `isElectron` decides the desktop-only gating.

## Checklist

1. Three sections: "Agent access", "Browsing", "Recordings".
2. In the web build the desktop-only groups are inert with the message "Only
   available in the desktop app.", while Search engine stays live.
3. Viewport, zoom and appearance sit behind the Advanced disclosure.
4. The profiles row's control is an outline "Add profile" menu with a plus icon.
5. Each profile line shows a rename field, a "Default" badge on the default one,
   and a ⋯ menu.
6. The profile menus' destructive item reads "Remove profile and data".
7. Both profile dialogs use curly quotes around the profile name and the exact
   body sentences.
8. Choosing "Custom" reveals a "Custom search URL" row with the `%s`
   placeholder.
9. The viewport row shows width and height fields plus a rotate button for every
   size except "Fill panel".
10. Frame-rate options read "<n> fps"; selects are 160px wide from 640px up.
11. Every device-preference row shows a reset button when it is off-default,
    with the exact `aria-label` listed above.
