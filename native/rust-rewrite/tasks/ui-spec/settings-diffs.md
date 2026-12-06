# settings-diffs

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).
Page title in nav and breadcrumb: **"Diffs & pull requests"**.

## Original files read

- `apps/web/src/routes/_chat.settings.diffs.tsx` → `DiffsSettingsPanel`
- `apps/web/src/components/settings/SettingsPanels.tsx` lines 1626–1833
  (`DiffColorsSettingsRow`, `DiffsSettingsPanel`), labels at 168–171
- `apps/web/src/components/settings/IntegrationsSettings.tsx` lines 833–862
  (`PullRequestLinksOpenInAppSetting`)
- `apps/web/src/components/settings/settingsSearch.ts`

Route path: `/settings/diffs`. **Device-only** — no scope sentence, no gate.

## Component tree

```
SettingsPageContainer
├ SettingsSection id="diffs"          "Diffs"
│   ├ SettingsRow "Diff layout"               #diff-layout
│   ├ SettingsRow "Hide whitespace changes"   #hide-whitespace-changes
│   ├ SettingsRow "Default diff file state"   #default-diff-file-state
│   └ SettingsRow "Diff colors"               #diff-color-scheme
└ SettingsSection id="pull-requests"  "Pull requests"
    ├ SettingsRow "Open pull requests and changes panels proactively"  #proactive-panels
    └ SettingsRow "Open pull requests in T3 Code"  #pull-request-links-open-in-app
```

## Rows

**Diff layout** — Select `size="sm"`, width 100% / 160px (`sm:w-40`),
`aria-label` "Diff layout". Options "Stacked" and "Split" (no check indicator;
`hideIndicator`). Description: "Show diffs stacked or side by side. The toggle in
the diff toolbar changes this too." The diff panel's own layout toggle writes the
same key, so both must stay in step (see `panel-diff.md`).

**Hide whitespace changes** — Switch, `aria-label` "Hide whitespace changes by
default". Description: "Set whether the diff panel ignores whitespace-only edits
by default."

**Default diff file state** — Select `size="sm"`, 160px, `aria-label` "Default
diff file state". Options "Expanded" and "Collapsed". Description: "Start with
files expanded or collapsed when opening diffs or a pull request's Code tab."
Stored as a boolean, so the select maps `collapsed` ⇔ true.

**Diff colors** — Select `size="sm"` inside a 160px wrapper (`w-full sm:w-40`),
`aria-label` "Diff colors". The trigger carries a swatch pair before the label:
two 8px circles with a 4px gap, `--diff-deletion` then `--diff-addition`, and the
pair is **reversed** (`flex-row-reverse`) when the scheme is blue & orange.
Trigger text: "Red & green" or "Blue & orange". Options: "Red & green (default)"
and "Blue & orange". Description: "Choose colors for additions and deletions,
including change counts."

**Open pull requests and changes panels proactively** — Switch, `aria-label`
"Open pull requests and changes panels proactively". Description: "Open linked
pull requests first. Otherwise, open Changes for edits to at least 3 files or 50
lines."

**Open pull requests in T3 Code** — Switch, `aria-label` "Open pull requests in
T3 Code". Description: "Clicking a pull request link opens it in T3 Code. Turn
off to open pull request links like any other link, on your git host." This row
reads the **client** settings and writes through `useUpdatePrimarySettings`, and
its reset arrow appears only while the value is off (the default is on);
`aria-label` "Reset open pull requests in T3 Code to default".

## States

- No loading, empty or error state.
- Reset arrows on every changed value; `aria-label`s follow the row titles.
- Nothing server-scoped, so no managed or permission overlay here.

## Interactions

Every control writes on change. Opening a diff elsewhere in the app picks up the
new defaults on its next mount; an open diff panel follows the layout key live.

## Data

| Row | Key | Values |
| --- | --- | --- |
| Diff layout | `diffLayout` | `stacked` \| `split` |
| Hide whitespace changes | `diffIgnoreWhitespace` | bool |
| Default diff file state | `diffFilesCollapsed` | bool (`collapsed` = true) |
| Diff colors | `diffColorScheme` | `red-green` \| `blue-orange` |
| Proactive panels | `proactivePanelsEnabled` | bool |
| PR links in app | `pullRequestLinksOpenInApp` | bool (primary settings write) |

No RPC tags of this page's own.

## Checklist

1. Two sections, "Diffs" (four rows) then "Pull requests" (two rows).
2. Nav and breadcrumb read "Diffs & pull requests", not "Diffs".
3. Three selects are 160px on desktop, full width below 640px.
4. Diff-colors trigger shows two 8px dots before the text, order swapped
   between the two schemes, deletion colour first in red & green.
5. Option label "Red & green (default)" includes the parenthetical; the trigger
   does not.
6. Select items on this page show no check mark (indicator hidden).
7. Two switches in Diffs/PR sections carry the long descriptions verbatim,
   including the "at least 3 files or 50 lines" sentence.
8. PR-links reset arrow shows only when the switch is off.
9. No scope sentence.
