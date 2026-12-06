# settings-archived

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.archived.tsx` (7) → `ArchivedThreadsPanel`
- `apps/web/src/components/settings/ArchivedThreadsPanel.tsx` (372)
- `apps/web/src/components/RelativeTime.tsx`, `components/ProjectFavicon.tsx`
- `apps/web/src/components/settings/settingsSearch.ts` (row `archive`)

Route path: `/settings/archived`. Nav label "Archived threads", group "Threads".

## Layout

`SettingsPageContainer` (max-w 896, px 20 / 24 above sm, pt 24, pb 48, gap 32)
holding **one `SettingsSection` per project group**, in project order. Each
section's `title` is the project's display title and its `icon` is the project
favicon (`ProjectFavicon`, 16px square, rendered in the section heading row).
The first section carries the anchor id `#archive`; later ones have no id.

Inside a section the rows are **chunked 50 at a time** into plain `div`s with
`*:not-first:border-t *:not-first:border-border/50` — a 1px top divider at
`--border` 50% alpha between adjacent rows, none above the first. Each chunk is
virtualised: it mounts its rows only while within 1200px of the scroll
viewport (`[data-settings-page-scroll]` is the scroll root); when unmounted it
holds a fixed height of `rowCount × measured row height`, seeded at **67px per
row** before the first measurement. A GPUI port can keep the estimate and
replace the intersection observer with the list's own viewport range.

### A thread row

`SettingsRow` with `className="rounded-none"` (the shared row's corner radius is
cancelled because rows are stacked flush).

- **title** — the thread's title, single line, 14px `--foreground`.
- **description** — 12px `--muted-foreground`. With more than one environment in
  scope it is prefixed `"<environment label> · "` and the whole line truncates
  (`block truncate`). Then, verbatim: `Archived <relative time> · Created
  <relative time>`. The archived time falls back to the created time when the
  thread has no `archivedAt`. `RelativeTime` renders the usual "2 days ago"
  style and retitles itself with the absolute timestamp.
- **control** — a `shrink-0` row of two icon buttons, 8px apart:
  1. **Unarchive** — `outline` `icon-sm` (28px square), icon `ArchiveX` at 14px
     (`size-3.5`). Tooltip "Unarchive". `aria-label` = `Unarchive <title>`.
  2. **Delete** — `destructive-outline` `icon-sm`, icon `Trash2Icon` 14px.
     Tooltip "Delete" (translator context: "verb, deletes a thread").
     `aria-label` = `Delete <title>`.
  Both disable while that thread's action is in flight.

### Right-click

Right-clicking a row opens the native context menu at the pointer with the same
two items ("Unarchive", "Delete"; delete marked destructive) and runs the same
action. A failure to open it raises the toast "Archived thread action failed".

## States

**Empty / loading / error** — when there are no groups the page renders a single
section whose title comes from the registry ("Archived threads"; the anchor id is
omitted while loading) with one row:

| state | title | description |
| --- | --- | --- |
| loading | spinner + "Loading archived threads" | "Checking connected environments." |
| error | `ArchiveIcon` 14px muted + "Could not load archived threads" | the error text, else "Archived threads will appear here." |
| empty | `ArchiveIcon` 14px muted + "No archived threads" | "Archived threads will appear here." |

The icon/spinner sits in an `inline-flex items-center gap-2` with the title text,
so the 8px gap is inside the row title, not the row layout.

**Populated** — sections per project; rows as above. Deleting asks for
confirmation through the shared thread-delete confirm flow
(`confirmAndDeleteThread`), not inline. Unarchive and delete both show a stacked
thread toast on success and, on failure, a toast titled "Failed to unarchive
thread" / "Failed to delete thread" with the thrown error's message, or "An
error occurred." when it has none.

**Disabled** — both buttons of a pending row.

## Data

- Archived threads come from the archived-threads store for every connected
  environment (`refreshArchivedThreads()` re-reads it). Fields read: `id`,
  `environmentId`, `environmentLabel`, `projectId`, `title`, `archivedAt`,
  `createdAt`.
- Project grouping and labels come from the settings scope's project snapshot
  and `settingsScopeEnvironmentLabels` (an environment shows as
  `primary (secondary)` when it has both).
- Writes: `unarchiveThread(ref)` and `confirmAndDeleteThread(ref)` from
  `useThreadActions`. Keys are `scopedThreadKey(scopeThreadRef(env, id))`.
- The native context menu goes through `readLocalApi()?.contextMenu.show`.
- No settings keys are read or written by this page.

## Checklist

1. One section per project, project favicon beside the section title.
2. Rows are flush, separated by a 1px `--border/50` divider, with no rounded
   corners.
3. Row description reads `Archived <when> · Created <when>`, and gains an
   `<environment> · ` prefix only with several environments in scope.
4. Two 28px icon buttons per row: outline archive-x, then destructive-outline
   trash, 8px apart, icons 14px.
5. Tooltips read "Unarchive" and "Delete".
6. Empty state is a single row: archive icon + "No archived threads" over
   "Archived threads will appear here."
7. Loading state swaps the icon for a small muted spinner and the strings for
   "Loading archived threads" / "Checking connected environments."
8. Error state title "Could not load archived threads" with the error as the
   description.
9. Both buttons grey out while that row's action runs.
10. Long lists stay smooth: rows mount in blocks of 50.
11. Right-click offers Unarchive and Delete, Delete styled destructive.
12. Delete routes through the shared confirmation, never deleting on one click.
