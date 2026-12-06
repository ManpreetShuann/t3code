# settings — the shared settings shell

Every `settings-*.md` spec in this folder describes only its page body. The
modal, the left nav, the header, the scope sentence and the row/section
primitives are here. Pixels and token names follow [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.tsx` (220 lines) — the layout route
- `apps/web/src/components/AppRouteModal.tsx` — modal shell and close button
- `apps/web/src/components/settings/SettingsSidebarNav.tsx` (463) — left nav + search
- `apps/web/src/components/settings/SettingsBreadcrumb.tsx` — header breadcrumb
- `apps/web/src/components/settings/settingsLayout.tsx` (676) — `SettingsPageContainer`,
  `SettingsSection`, `SettingsRow`, `SettingResetButton`, search-target plumbing
- `apps/web/src/components/settings/SettingsGroup.tsx` — the card that holds rows
- `apps/web/src/components/WorkspacePageContainer.tsx` — page width and padding
- `apps/web/src/components/settings/settingsSearch.ts` (1800+) — nav groups, labels,
  the searchable-setting registry (anchor id + title + page for every row)
- `apps/web/src/components/settings/SettingsScopeContext.tsx`,
  `SettingsScopeSentence.tsx` (448), `SettingsScopeNotice.tsx` (186) — scope
- `apps/web/src/components/settings/settingsScopeNavigation.ts`,
  `useRenderedSettingsPathname.ts`, `useSettingsSectionPrefetch.ts`,
  `settingsSectionNavigation.ts`, `scopedSettings.ts`, `useScopedSettings.ts`

Route path: `/settings/<page>`; `/settings` redirects to `/settings/general`
(replace). Search params `?project=&machine=&checkout=` survive navigation
between pages (a `retainSettingsScope` middleware); the URL hash names a
setting to reveal.

## Frame, top to bottom

```
AppRouteModal                      full-screen dialog over the workspace
└ Viewport  fixed inset-0, z 50, centered; padding 24 (sm) / 40 (lg); none below sm
  ├ DialogBackdrop                 dimmed workspace behind
  └ Popup   size-full, max 1280x960 (sm:max-w-[80rem] max-h-[60rem]),
            bg --background, radius 16 (sm:rounded-2xl), 1px border,
            shadow-2xl/40, open/close 150ms scale 0.985 + fade
    └ div.relative.flex.flex-1 (min-h-0)
      ├ SettingsSidebarNav   nav, width 240 (max-md: 56 icon rail),
      │                      1px inline-end border, bg --sidebar
      └ div.flex-1.flex-col
        ├ header  height 48, shrink-0, 1px bottom border,
        │         padding-inline-start 20, -end 8, gap 12
        │   ├ SettingsBreadcrumb      "Settings" / <page>
        │   └ right cluster (ms-auto, gap 4)
        │       ├ RestoreDeviceDefaultsButton   only on /settings/general
        │       └ AppRouteModalClose            icon-sm ghost X
        └ content  key = scope, min-h-0 flex-1 column
            └ SettingsScopeBoundary → <Outlet/> (the page spec)
```

Below `sm` (640) the popup fills the window, adds a top inset equal to the
native titlebar height, and the strip it leaves is still a window drag region.

## Left nav

- Column, width 240px; under `md` (768) it collapses to a 56px icon rail whose
  labels and group headings become screen-reader-only. While the compact search
  is open the rail expands to the full width and overlays the page (absolute,
  inset-y-0, z 10).
- `SidebarContent` → `SidebarGroup` (8px padding) → column, gap 8.
- **Search row.** Height 32, radius 6, padding-inline 8, py 6, gap 8,
  `text-sm font-medium`, `--sidebar-muted-foreground`; hover
  `--sidebar-row-hover` + `--sidebar-foreground`. Magnifier icon 16px at 80%
  alpha, then a borderless input, then either a `Kbd` showing `/` (idle) or an
  `icon-micro ghost-muted` X with `aria-label` "Clear settings search".
  Placeholder "Search", `aria-label` "Search settings", `role="combobox"`,
  `aria-autocomplete="list"`. Hidden below `md` until the compact search opens;
  the rail then shows a magnifier-only row with `aria-label` "Search settings".
- **Groups** (order and headings, from `settingsNavGroups`):
  1. (heading "Preferences", hidden) General, Appearance, Chat,
     Diffs & pull requests, Keybindings, Voice, SnapShots
  2. "Agents" — Providers, Threads, Browser, Devices, Scheduled tasks
  3. "Code" — Projects, Source control & issues, Worktrees
  4. "Connections" — Environments, Sharing & access, Secrets
  5. (heading "More", hidden) Maintenance, Labs, About, Archive

  Groups are 16px apart, rows 4px apart. A visible heading is px 8,
  `text-xs font-medium`, `--sidebar-muted-foreground` at 80%. Below `md` each
  group gains a 1px top border and 16px top padding (not the first).
  **Secrets is present only when some environment's server enables secret
  providers** (`useHasSecretProvidersEnvironment`).
- **Nav row** = `SidebarMenuButton` default size: height 32, radius 8,
  inline padding 10, gap 8, `text-sm`, icon 16px in `--sidebar-icon-color`,
  label truncates. Selected row gets `--sidebar-row-selected`, `font-medium`,
  `--sidebar-foreground` icon, `aria-current="page"`. Hover/focus prefetches the
  section's route chunk.
- Nav labels differ from page titles only for Source control & issues and
  Sharing & access (same English text, separate translation entries).
- Icons (lucide): general `Settings2`, appearance `Palette`, chat
  `MessageSquareText`, diffs `FileDiff`, keybindings `Keyboard`, voice `Mic`,
  snap-shot a custom `snap-shot` glyph (rounded frame + window rect + lens
  circle), providers `Bot`, threads `MessagesSquare`, browser `Globe`, devices
  `Smartphone`, scheduled-tasks `CalendarClock`, projects `PanelsTopLeft`,
  source-control `GitBranch`, worktrees `FolderTree`, connections `Server`,
  access `ShieldCheck`, secrets `KeyRound`, maintenance `Wrench`, labs
  `FlaskConical`, about `Info`, archived `Archive`, diagnostics `Wrench`.
- `SidebarFooter` (hidden below `md`): lazy `T3ConnectSidebarSignIn` then
  `T3ConnectSidebarAvatar`.

### Search results state

Typing replaces the group list with a `role="listbox"` of results
(`id="settings-search-results"`, `aria-label` "Settings search results"). Each
row is a `SidebarMenuButton size="sm"` with `h-auto min-h-10` (40px),
`role="option"`, holding `PickerRowContent`: the section icon, the setting title
(`text-sm font-medium`, `--sidebar-foreground`), and the page name underneath
(`text-2xs`, `--sidebar-muted-foreground` at 75%). Pointer move sets the
highlight; pointer enter prefetches.

Empty: a centered `role="status"` paragraph, px 8, py 24, `text-xs`,
`--sidebar-muted-foreground`, text **"No settings found"**.

Keyboard: `Cmd/Ctrl+F` or bare `/` focuses and selects the search field from
anywhere in the modal (suppressed inside inputs, other dialogs, popups, context
menus and keybinding capture fields); `ArrowDown`/`ArrowUp` wrap the highlight
and prefetch; `Enter` opens the highlighted result; `Escape` clears the query
(only when there is one). Picking a result navigates to its page with the
anchor as the hash, then scrolls/focuses/pulses the target.

Arrow keys over the section list move between nav rows
(`handleSettingsSectionKeyDown`).

## Header

`SettingsBreadcrumb`: "Settings" + separator + the current page's label, the
last one `aria-current` and truncating. Pages without a nav entry use their own
label — "Diagnostics", "Open source licenses" — and highlight their parent nav
row (diagnostics → Maintenance, open-source-licenses → About).

On `/settings/general` only, the header also holds **"Restore device defaults"**
(`Button size="xs" variant="ghost"`, `RotateCcw` 14px icon; the label is
screen-reader-only below `sm`). Disabled while nothing differs from the
defaults. Pressing it remounts the page body (a restore signal keyed into the
content div).

Close: `icon-sm ghost` X, `aria-label` "Close", tooltip **"Close (Esc)"** on the
bottom side. `Esc` or a backdrop press also closes and returns to the page
behind; a keyboard close restores focus to the opener.

## Page body

`SettingsPageContainer` → scroll area (`overflow-y-auto`, top fade, scrollbar
gutter on both sides) → `WorkspacePageContainer`:

- centered column, `max-w-4xl` = 896px by default (`width="wide"` 1024,
  `"expanded"` 1152), full width otherwise
- padding: inline 20 (`sm:` 24), top 24, bottom 48
- gap between children 32px (the container's own `gap-6` is overridden to
  `gap-8` by the settings container)
- first child is always the scope sentence (see below), then the page's sections

### `SettingsSection`

```
section (space-y-10 between title and group: space-y-2.5 = 10px)
├ header row   min-h 28, px 12 (sm:16), wraps, gap-x 16 gap-y 4
│  ├ h2  min-h 28, gap 8, text-base (16/24) font-semibold --foreground, optional icon
│  ├ titleAction (inline, right of the title)
│  └ headerAction (right edge, min 28x28)
└ SettingsGroup
```

`SettingsGroup variant="grouped"` (default): radius 12, 1px `--border` at 60%,
background `--card` at 40%, `shadow-xs/5`; children after the first get a 1px
top border at `--border` 50% and rows lose their own radius. `variant="plain"`
drops the card and spaces children 4px apart. `hideTitle` keeps the `h2` for
screen readers only.

### `SettingsRow`

```
div[data-slot=settings-row]   radius 12, px 12 (sm:16),
                              py 12, or pt 12 pb 4 when the row has children
└ grid at row width ≥ 512px: [1fr auto], items-center, gap 32
  (below that: a column with 12px gaps)
  ├ left column (space-y 4)
  │  ├ title line  min-h 20, gap 6
  │  │   ├ h3   text-sm font-medium --foreground
  │  │   ├ inheritance marker  20x20 (hidden until hover/focus when the value
  │  │   │                     is the built-in default or set on the environment)
  │  │   └ reset button slot   20x20
  │  ├ description   max-w-2xl, text-xs leading-normal --muted-foreground
  │  └ status        pt 2, text-xs --muted-foreground
  └ control cluster  gap 8; right-aligned on the wide layout, where a select
                     trigger is forced to min-w-40 (160px)
└ children (extra controls under the row)
```

`aria-disabled` on the row drops it to 64% opacity and paints every descendant
`--muted-foreground`.

**Reset.** `SettingResetButton` is an `icon-micro ghost-muted` button with a 12px
`Undo2` icon, `aria-label` "Reset `<title>` to default" (or "Reset override to
default"), tooltip **"Reset to default"** — **"Reset to inherited value"** in a
project scope. It appears only when the value differs from what the scope
inherits, and moves focus back to the row before it unmounts.

**Inheritance marker** (`SettingInheritance`) summarises where the value comes
from, one of: "Mixed across selected environments", "Overridden for this
project", "Inherited from the repository's t3.json", "Inherited from
environment", "Inherited from `<environment>`", "Set on the environment",
"Built-in default". In an "all projects" scope it also lists the projects that
override the setting, with a link into each and a clear-override action.

**Inert control states.** When a control cannot be changed it is wrapped
`inert` at 50% opacity with a focusable tooltip carrying the reason:

| Cause | Tooltip |
| --- | --- |
| administrator policy on the setting path | "Managed by `<organization>`." |
| a contract-level denial for the row | the row's own `managed` message |
| the connection cannot write settings | "This connection lacks permission to change settings on `<environments>`." / "…on the selected environment." / "…on the primary environment." |
| environment disconnected | "Reconnect the selected environment to change this setting." |
| no primary environment | `PRIMARY_SETTINGS_UNAVAILABLE_MESSAGE` |
| environment-wide setting inside a project scope | "Environment-wide setting. Select an environment to change it." |
| device preference inside a project scope | "Saved on this device. Select All projects to change it." |

`SettingsUnavailableGroup` wraps a whole group when a capability is missing: a
`--muted` 20% band, py 6, with a 14px `Info` icon in `--warning` and the reason
in `text-xs leading-relaxed --muted-foreground`, and the controls below at 64%
opacity.

`PolicyTooltip` is an `icon-micro ghost-muted` button with a 14px `Info` icon,
`aria-label` "Background policy details", tooltip on top.

### Search anchors and reveal

Every section and row may carry an `id`. `#<id>` in the URL scrolls that element
to the centre, focuses it (`tabIndex -1`) and plays a one-shot
`settings-search-target-pulse` highlight; the hash is then cleared. Reduced
motion skips smooth scrolling and the pulse. Opening a collapsed group waits for
its height transition before re-centring. `settingsSearch.ts` holds the registry
of anchor ids, titles and search terms — the per-page specs name the ids.

## Scope

`SettingsScopeProvider` reads `?project`, `?machine`, `?checkout`. Pages in
`SETTINGS_DEVICE_ONLY_PATHS` — general, appearance, chat, diffs, snap-shot,
connections, access, about — plus projects, show **no** scope sentence and are
never gated by it. Providers and secrets force a single environment.

**Scope sentence** (first child of every other page): one paragraph, px 12
(`sm:` 16), `text-sm`, `--muted-foreground`, wrapping, gap-x 6 gap-y 4, with
inline menu buttons. Four wordings:

- "Applying settings for `<project>` across `<environments>`" (default)
- "Applying settings for `<project>` on `<environment>`" (an environment picked)
- "…across `<environments>` in `<checkout>`" / "…on `<environment>` in
  `<checkout>`" when the project has checkouts

Menu labels: "All projects" / "Unavailable project", "All environments" /
"No environments" / "Unavailable environment" / "Offline", "All checkouts" /
"Unavailable checkout". `aria-label`s "Project scope", "Environment scope",
"Checkout scope"; each menu has a search field ("Search projects", "Search
environments", "Search checkouts") and shows **"No matches found."** when empty.
Changing a menu navigates with all three axes set and no hash, without
resetting scroll, and remounts the page body (the content div is keyed on the
scope).

**Scope gates** replace the whole page body:

| Condition | Body |
| --- | --- |
| scope unavailable | `SettingsPageContainer` with one `text-sm --muted-foreground` paragraph: the scope's own message |
| environment scope with nothing connected | "Reconnect `<label>` to change its settings." |
| the hash targets a setting the scope cannot show | `SettingsScopeNotice` (below) |

`SettingsScopeNotice` is a `role="status"` paragraph (px 12 `sm:`16, `text-sm`,
`--muted-foreground`) over a list of pickable targets, each row a button with a
favicon or 16px icon, a `text-sm font-medium` label, a `text-xs
--muted-foreground` detail and a trailing 16px `ChevronRight`; one row is "Open
all environments" with a `Layers` icon. Messages:

- "`<title>` requires a supporting environment. Choose one to continue."
- "`<title>` requires a supporting environment. Connect or update an environment
  to continue."
- "`<title>` is not available for the selected target. Choose its owning scope to
  continue."

## Data

Settings read and write through the scope hooks, not per-page RPCs:

- `useScopedSettings()` / `useUpdateScopedSettings()` — read and patch
  `ServerSettings` for the selected targets (environment, project override, or
  checkout). A write is a settings patch to each target environment's server;
  `DEFAULT_SERVER_SETTINGS` from `@t3tools/contracts` supplies the defaults a
  reset returns to and the "Built-in default" marker compares against.
- `useClearScopedSettings()` / `useClearProjectOverrides()` — remove overrides.
- Device-only pages use the client settings store (`useSettings`,
  `DEFAULT_UNIFIED_SETTINGS`), saved on the device, not the server.
- Write permission is `AuthSettingsWriteScope` per environment;
  `serverConfig.managedPolicy` locks setting paths (`isManagedSettingPath`),
  and `serverConfig.environment.capabilities.*` hides or disables features.
- `useSettingsRestore()` backs "Restore device defaults" and reports the labels
  of the settings that changed.

Redirect-only routes, kept for old links (`movedSettingsPath`):
`/settings/beta` → `/settings/labs`, `/settings/integrations` →
`/settings/browser`, `/settings/storage` → `/settings/maintenance`. They render
nothing of their own.

## Checklist

1. Modal is centred with a 24/40px gutter, 1280x960 cap, 16px radius, 1px
   border, dimmed workspace behind.
2. Nav column is exactly 240px with a 1px inline-end border and
   `--sidebar` background; the icon rail is 56px below 768.
3. Nav order and the two visible headings ("Agents", "Code", "Connections" is
   visible too; "Preferences" and "More" are not).
4. Secrets row absent unless an environment enables secret providers.
5. Selected nav row uses `--sidebar-row-selected` with `font-medium`, and the
   icon turns `--sidebar-foreground`.
6. Search row: 32px tall, `/` key cap when idle, X when typing, "No settings
   found" centred when a query matches nothing.
7. Header is 48px tall with a 1px bottom border, breadcrumb "Settings / <page>",
   close X at the right; "Restore device defaults" only on General and disabled
   when nothing changed.
8. Page column is capped at 896px, 20/24px side padding, 24px top, 48px bottom,
   32px between sections.
9. Section title is 16px semibold with a 10px gap to its card.
10. Group card: 12px radius, 1px `--border/60`, `--card/40` fill, 1px dividers
    between rows.
11. Row: 12/16px side padding, 12px vertical, title 14px medium, description
    12px `--muted-foreground`, control right-aligned, select ≥ 160px.
12. Row collapses to a stacked column when the row itself is narrower than
    512px.
13. Reset arrow appears only on a changed value and reads "Reset to default"
    ("Reset to inherited value" in a project scope).
14. A locked or unavailable control is 50% opaque, non-interactive, and its
    tooltip carries the exact reason sentence.
15. Scope sentence present on every page except the device-only list, with the
    right preposition ("across" vs "on") and "All projects" / "All environments".
