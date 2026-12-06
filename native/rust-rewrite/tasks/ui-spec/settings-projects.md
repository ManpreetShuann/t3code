# settings-projects

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.projects.tsx` → `ProjectsSettings`
- `apps/web/src/components/settings/ProjectsSettings.tsx` (79)
- `apps/web/src/components/settings/ProjectSettingsPanel.tsx` (761)
- `apps/web/src/components/settings/ProjectActionsSettings.tsx` (219)
- `apps/web/src/components/settings/ProjectActionsList.tsx`,
  `EnvironmentIconPicker.tsx`, `SettingsScopeNotice.tsx`
- `apps/web/src/components/settings/settingsSearch.ts`

Route path: `/settings/projects`. This page is **in** `SETTINGS_DEVICE_ONLY_PATHS`
for gating purposes (the boundary passes it through untouched) yet it does render
the scope sentence, because the scope *is* the page's subject: it chooses which
project to edit.

## Layout

The page is not a plain `SettingsPageContainer`. It is a column
(`flex min-h-0 flex-1 flex-col`) with an optional fixed header strip and then one
of three bodies.

```
div.flex-1.flex-col
├ header strip            (only with an environment in scope)
│   shrink-0, 1px bottom border --border/60, px 24, py 12
│   └ SettingsRow "Import projects and their threads"
│       description = the environment's label
│       control = [Open] (outline sm) → /welcome#projects:<environmentId>
└ body, one of
  ├ a project is selected → ProjectSettingsPanel
  ├ the scope is unavailable → the unavailable body
  └ nothing selected → SettingsPageContainer (gap 24)
        ├ ProjectActionsSettings      section "Actions"
        └ SettingsScopeNotice inline target="project"
            "Choose a project to manage its name, icon, checkouts and actions."
```

**Unavailable body:** a `SettingsPageContainer` holding the scope's own message
(14px `--muted-foreground`) and, when a machine or checkout is pinned in the URL,
an `xs outline` button with a `Layers` icon labelled **"Show all environments"**
that clears the environment axis. The project panel stays mounted across
regrouping, so a project whose key changed keeps its place.

## ProjectSettingsPanel

```
SettingsSection id="project-overview"  title "Project"  (hideTitle)
├ SettingsRow "Name"
├ SettingsRow "Project icon"
├ SettingsRow "Pin"
└ SettingsRow "Archive"
SettingsSection "Checkouts"
├ one SettingsRow per member checkout
└ a grouping-rule row
ProjectActionsSettings → SettingsSection id="project-actions" "Actions"
SettingsSection "Danger"
└ SettingsRow "Remove project" / "Remove checkout" / "Remove this project everywhere"
```

**Name** — text field, `aria-label` "Project name". Description: "The shared name
for this project group in the sidebar and thread lists."

**Project icon** — description shows the chosen favicon path or **"Automatic"**.
Controls: an `outline sm` button **"Choose icon"** (`aria-label` "Choose a
project icon") opening the icon picker, and an `outline sm` button **"Choose
file"** (`aria-label` "Choose a project icon file"). Reset `aria-label` "Reset
project icon to default".

**Pin** — Switch, `aria-label` "Pin project". Description: "Pinned projects come
first in project pickers." A failed write raises a toast titled "Failed to pin
project" / "Failed to unpin project".

**Archive** — control is an `outline sm` button whose label is "Archive" or
**"Unarchive"**. Description: "Hides the project from project pickers. Threads
and files are kept." (archived: "Hidden from project pickers. Threads and files
are kept."). Failures: "Failed to archive project" / "Failed to unarchive
project".

**Checkouts** — one row per member: title = the environment's label (or
"Environment"), description = the checkout's workspace root path. Each row can be
removed (`aria-label` "Remove checkout `<path>`"). A per-member grouping control
carries `aria-label` "Grouping rule for `<path>` on `<environment>`" and offers
**"Use global default"**. A checkout no longer present reads: "This checkout is
no longer available in the selected project and environment."

**Actions** — section "Actions" with one row titled "Actions", description
"Commands that run in this project's checkout or its worktree, with optional
shortcuts." Header controls: an `xs ghost` menu **"Import scripts"** whose item
is **"Import from t3.json"** with the hint "Add actions declared by this checkout
without editing them first.", and an `xs outline` button **"Add action"**. Import
failure body: "Failed to import action."

Two extra rows appear conditionally:
- "Different actions across checkouts" — "Narrow the selection above to one
  checkout to edit its list. Adding an action here adds it to every selected
  checkout."
- "t3.json is invalid" — "A t3.json exists in this checkout but fails to parse,
  so every action and icon it declares is ignored. Check the JSON syntax and icon
  values."

**Danger** — one row. Title and button label depend on the scope: "Remove
checkout" (a checkout is selected), "Remove this project everywhere" (several
members) or "Remove project". Button variant `destructive-outline`, label "Remove
checkout" / "Remove all entries" / "Remove project". Descriptions:

- checkout: "Deletes the selected machine's checkout entries and their threads.
  Other machines and files on disk are not touched."
- several members: a pluralised sentence counting the entries.
- single: "Deletes the project entry and its threads. Files on disk are not
  touched."

## States

- **No project selected:** the Actions section plus the inline "Choose a
  project…" notice.
- **Unavailable scope** (project or checkout missing): the unavailable body, with
  the "Show all environments" escape when an axis is pinned.
- **No environment in scope:** the import header strip is absent.
- **Archived project:** the Archive row's description and button flip.
- **Invalid t3.json / mixed checkouts:** the two extra Action rows.
- Write failures surface as toasts, listed above.

## Data

Project reads come from the sidebar project snapshot in the settings scope
(`groups`, `memberProjects`), not from a page RPC. Writes go through the project
mutations: rename, set icon / favicon path, pin, archive, remove project or
checkout, and the project-action CRUD plus the t3.json import. Registry rows:
`project-overview` ("Project overview"), `project-actions` ("Actions"),
`project-repositories` ("Repositories").

## Checklist

1. Import strip is a 1px-bordered band with 24px side padding and 12px vertical
   padding, showing the environment label as the row description and an "Open"
   button.
2. With no project selected the page shows the Actions section and the inline
   notice sentence verbatim.
3. Unavailable scope shows the scope message plus a "Show all environments"
   button with a layers icon, only when a machine or checkout is pinned.
4. Project section's heading is hidden (screen-reader only) while its rows show.
5. Icon row has two outline buttons, "Choose icon" and "Choose file", and shows
   "Automatic" when no icon is set.
6. Archive row flips label and description between Archive and Unarchive.
7. Checkout rows show the environment label as title and the path as
   description.
8. Actions header shows "Import scripts" (ghost) and "Add action" (outline).
9. Danger row uses a destructive-outline button and the right one of the three
   titles.
10. Scope sentence is present and is how a project gets selected.
