# settings-general

Shell, section/row geometry, scope rules: [settings.md](settings.md). Pixels and
tokens: [TOKENS-B.md](TOKENS-B.md). Row titles and anchors can be re-extracted
with `python3 -I native/rust-rewrite/tools/settings_rows_b.py --page
/settings/general`.

## Original files read

- `apps/web/src/routes/_chat.settings.general.tsx` → `GeneralSettingsPanel`
- `apps/web/src/components/settings/SettingsPanels.tsx` lines 860–1242
  (`GeneralSettingsPanel`), 100–180 (option label tables), 488+
  (`useSettingsRestore`)
- `apps/web/src/components/settings/NotificationSettings.tsx` (86)
- `apps/web/src/threadNotifications.ts` (notification mode labels)
- `apps/web/src/components/settings/settingsSearch.ts` (row titles, anchors)

Route path: `/settings/general`. This is the landing page of `/settings`.
**Device-only**: no scope sentence, no scope gate. It is also the only page with
the header's "Restore device defaults" button.

## Component tree

```
SettingsPageContainer (max-w 896, px 20/24, pt 24, pb 48, 32px between sections)
├ SettingsSection id="notifications"  title "Notifications"
│   ├ SettingsRow  "Thread notifications"      (NotificationSettings)
│   └ SettingsRow  "In-app notifications"      id #in-app-notifications
├ SettingsSection id="sidebar"        title "Sidebar"
│   ├ SettingsRow  "Project grouping"          #project-grouping
│   ├ SettingsRow  "Project order"             #project-order
│   └ SettingsRow  "Working section"           #working-shelf
├ SettingsSection id="confirmations"  title "Confirmations"
│   ├ SettingsRow  "Unpin confirmation"        #unpin-confirmation
│   ├ SettingsRow  "Archive confirmation"      #archive-confirmation
│   ├ SettingsRow  "Delete confirmation"       #delete-confirmation
│   ├ SettingsRow  "Terminal close confirmation" #terminal-close-confirmation
│   └ SettingsRow  "Quit shortcut"             #quit-confirmation  (Electron only)
└ SettingsSection id="display"        title "Display"
    ├ SettingsRow  "Language"                  #language
    └ SettingsRow  "Time format"               #time-format
```

Section titles are 16px semibold; each section's rows sit in one grouped card.

## Rows

### Notifications

**Thread notifications** — Select, `size="sm"`, width 100% below `sm` else
224px (`sm:w-56`), `aria-label` "Thread notifications", right-aligned popup.
Options, in this order: "Off", "Notifications only", "Sound only",
"Notifications with sound".
Description (default): "System alerts when a thread finishes, fails, or needs
input or approval. Applies to this device while T3 Code is open."
The description is replaced by a permission message once a desktop-notification
option is chosen and the request does not succeed:

- not a secure context or no `Notification` API: "Notifications need a supported
  browser over HTTPS, or the desktop app. Sound only is still available."
- the request threw: "Notifications are unavailable in this browser. Sound only
  is still available."
- permission not granted: "Allow notifications in your browser or system
  settings, then choose this option again. Sound only is still available."

While the permission prompt is open the select is **disabled**. Choosing a sound
option unlocks the notification audio element first.

**In-app notifications** — Switch, `aria-label` "In-app notifications".
Description: "Show a toast when another thread finishes, fails, or needs input or
approval while this app has focus."

### Sidebar

**Project grouping** — Switch, `aria-label` "Project grouping".
Description: "Combine matching repositories across environments."
The switch maps a three-value mode: turning it off remembers the previous
grouping mode and writes `separate`; turning it on restores the remembered mode.

**Project order** — Select `size="sm"`, width 100% / 176px (`sm:w-44`),
`aria-label` "Project order". Options: "Last user message" (`updated_at`),
"Created at" (`created_at`), "Manual" (`manual`).
Description: "Order of projects in the sidebar project picker and command
palette."

**Working section** — Switch, `aria-label` "Working section".
Description: "Fold working and monitoring threads into a Working section. They
return to the top of the inbox when they need you. The boring sidebar in Labs
has no Working section."

### Confirmations (all Switches)

| Title | `aria-label` | Description |
| --- | --- | --- |
| Unpin confirmation | Confirm thread unpinning | "Ask before unpinning a thread from the pinned section." |
| Archive confirmation | Confirm thread archiving | "Require a second click on the inline archive action before a thread is archived." |
| Delete confirmation | Confirm thread deletion | "Ask before deleting a thread and its chat history." |
| Terminal close confirmation | Confirm terminal closing | "Ask before closing terminals and stopping their running processes." |

**Quit shortcut** — rendered only in the Electron desktop app. Select
`size="sm"`, width 100% / 160px (`sm:w-40`), `aria-label` "Quit shortcut
behavior". Options: "Direct", "Hold", "Double press".
Description: "Hold mode also quits on two quick presses."

### Display

**Language** — Select `size="sm"`, width 100% / 160px, `aria-label` "Language".
First option "System default", then every supported locale under its **native**
name (`nativeLanguageName`), in `SUPPORTED_LOCALES` order. Shipped catalogs:
de, en, es, fr, ja, ko, pl, pt-BR, ru, sv, zh. A stored language outside that
list falls back to the system option.
Description: "System default follows your browser or OS language."

**Time format** — Select `size="sm"`, width 100% / 160px, `aria-label`
"Timestamp format". Options: "System default", "12-hour", "24-hour".
Description: "System default follows your browser or OS clock preference."

## States

- **Loading / empty / error:** none. Every row reads the device settings store,
  which is always present; the page has no RPC of its own and no skeleton.
- **Populated** is the only data state; each control shows the stored value.
- **Reset:** every row except the two notification rows renders a reset arrow
  (`icon-micro ghost-muted`, 12px `Undo2`, tooltip "Reset to default") as soon as
  its value differs from `DEFAULT_UNIFIED_SETTINGS`. `aria-label`s, verbatim:
  "Reset project grouping to default", "Reset project order to default",
  "Reset working section to default", "Reset unpin confirmation to default",
  "Reset archive confirmation to default", "Reset delete confirmation to
  default", "Reset terminal close confirmation to default", "Reset quit shortcut
  behavior to default", "Reset language to default", "Reset time format to
  default".
- **Disabled:** the notification select while a permission request is in flight.
  No row here is server-scoped, so the managed/permission/inert overlays
  described in settings.md do not apply on this page.
- **Hover/focus:** switch and select focus rings per TOKENS-B; the row itself
  does not change colour. The reset arrow is always visible when present (the
  hover-only hiding applies to the inheritance marker, which this page never
  shows).

## Interactions and keyboard

- Switch: click, `Space`, or `Enter` toggles and writes immediately. No
  confirmation, no undo beyond the reset arrow.
- Select: click or `Enter`/`Space` opens; arrows move; `Enter` picks; `Esc`
  closes. A pick writes immediately.
- Header "Restore device defaults" (shell) resets every changed device setting
  and remounts this page.
- `/` or `Cmd/Ctrl+F` focuses the nav search; `Esc` closes the whole settings
  modal.
- `#<anchor>` from search scrolls the row to the centre, focuses it and pulses it.

## Data

No page-level RPC tags. Reads and writes go through the scoped settings store
(`useScopedSettings` / `useUpdateScopedSettings`), which on this device-only page
resolves to the client settings store; a write patches exactly one key.

Keys written, in row order:

| Row | Key | Values |
| --- | --- | --- |
| Thread notifications | `notificationMode` | `off` \| `notifications` \| `sound` \| `notifications-and-sound` |
| In-app notifications | `inAppNotificationsEnabled` | bool |
| Project grouping | `sidebarProjectGroupingMode` | `separate` or the remembered grouping mode |
| Project order | `sidebarProjectSortOrder` | `updated_at` \| `created_at` \| `manual` |
| Working section | `sidebarWorkingShelfEnabled` | bool |
| Unpin confirmation | `confirmThreadUnpin` | bool |
| Archive confirmation | `confirmThreadArchive` | bool |
| Delete confirmation | `confirmThreadDelete` | bool |
| Terminal close confirmation | `confirmTerminalClose` | bool |
| Quit shortcut | `confirmQuit` | `direct` \| `hold` \| `double-click` |
| Language | `language` | a locale id or the system sentinel |
| Time format | `timestampFormat` | `locale` \| `12-hour` \| `24-hour` |

Side effects outside the store: `Notification.requestPermission()` and
`unlockNotificationAudio()`. The remembered grouping mode is kept in local
storage (`rememberEnabledProjectGroupingMode`).

## Checklist

1. Four sections in order: Notifications, Sidebar, Confirmations, Display, 32px
   apart, titles 16px semibold.
2. Twelve rows total (eleven outside Electron — no "Quit shortcut").
3. Row titles match the table above verbatim, including "Working section" and
   "Quit shortcut".
4. Select widths: 224px thread notifications, 176px project order, 160px quit /
   language / time format; all full-width below 640px.
5. Switch rows are Thread-grouping, Working section and the four confirmations;
   everything else is a select.
6. Descriptions are 12px `--muted-foreground` and wrap under the title, capped
   at 672px.
7. Reset arrow appears only on a changed value, 20x20 slot kept reserved so the
   title line never shifts.
8. Notification permission failure replaces the description text, and the select
   greys out while the prompt is open.
9. Language options are native names, with "System default" first.
10. Header shows "Restore device defaults", disabled until something differs.
11. No scope sentence on this page.
12. Page column capped at 896px and centred inside the 48px-tall header's
    content area.
