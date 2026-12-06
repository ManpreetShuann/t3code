# pull-requests — `/pull-requests`

Read `work.md` first: it holds the frame (`SidebarInset`, `WorkspacePageHeader`,
`WorkspacePageContainer`), the row geometry (`PULL_REQUEST_ROW_CLASS`,
`PULL_REQUEST_PAGE_ROW_CLASS`, `PULL_REQUEST_ROW_NUMBER_CLASS`,
`PullRequestRowGlyph`, `PullRequestRowLines`, `PullRequestRowAuthor`), the
shared states (`PullRequestListGhost`, `PullRequestsUnavailableState`), and the
shared filter controls (`PullRequestSearchInput`, `PullRequestCompactFilterMenu`,
`SavedViewsMenu`). Colour tokens and control primitives are in `TOKENS-B.md`.
This page is the largest consumer of all of it; only what is particular to it is
written out below.

The detail panel that fills the right half is its own spec:
`panel-pull-request-detail.md`. The tab strip is `panel-right-tabs.md`.

## Original files read

| File | Lines | What it gives |
| --- | --- | --- |
| `apps/web/src/routes/_chat.pull-requests.tsx` | 86 | route path, `validateSearch` |
| `apps/web/src/components/pullRequest/PullRequestsPage.tsx` | 1789 | all state, list body, toolbar wiring, shortcuts, close sweep |
| `apps/web/src/components/pullRequest/PullRequestsColumn.tsx` | 308 | header, condensing, in-flow toolbar |
| `apps/web/src/components/pullRequest/PullRequestListFilters.tsx` | 740 | search input, filters menu, author/label pickers |
| `apps/web/src/components/pullRequest/pullRequestListOptions.ts` | 71 | state / involvement / sort option tables |
| `apps/web/src/components/pullRequest/PullRequestListGroups.tsx` | 146 | group headers, deferred first paint |
| `apps/web/src/components/pullRequest/PullRequestListEmptyState.tsx` | 173 | the four empty states and the branch mark |
| `apps/web/src/components/pullRequest/PullRequestRow.tsx` | 268 | the row's own content |
| `apps/web/src/components/pullRequest/PullRequestSpeedActions.tsx` | 210 | Shift-revealed row actions |
| `apps/web/src/components/pullRequest/pullRequestList.logic.ts` | 742 | grouping, keys, facets |
| `apps/web/src/components/pullRequest/pullRequestListGroups.logic.ts` | 138 | group selection |
| `apps/web/src/components/pullRequest/pullRequestListPreferences.ts` | ~140 | preference schema, bounds, storage key |
| `apps/web/src/components/pullRequest/pullRequestSavedViews.ts` | ~65 | saved-view kind |
| `apps/web/src/state/pullRequests.ts` | 1060+ | the merged environment queries |
| `packages/client-runtime/src/state/pullRequests.ts` | 1380+ | RPC tags, stale times, action patching |

Route path: `/pull-requests`. Component: `PullRequestsPage`.

## Search params

Every key is optional and every invalid value is written back as explicit
`undefined`, so a parent route's raw search never survives the router's merge.
Two keys have defaults rather than `undefined`.

| Key | Type | Validation | Default |
| --- | --- | --- | --- |
| `selectedUrl` | string | trimmed, cut to 4096 | — |
| `involvement` | `"all" \| "reviewing" \| "authored"` | anything else becomes `"all"` | `"all"` |
| `state` | `"open" \| "closed" \| "merged" \| "all"` | anything else becomes `"open"` | `"open"` |
| `sort` | one of the seven sort values | must match `SORT_OPTIONS` | — |
| `repository` | string | trimmed, cut to 200 | — |
| `number` | integer | must be an integer `> 0` | — |
| `projectId` | `ProjectId` | schema-decoded | — |
| `environmentId` | `EnvironmentId` | schema-decoded | — |
| `host` | string | trimmed, then grapheme-bounded to 200 | — |
| `selectedProjectId` | `ProjectId` | schema-decoded | — |
| `selectedHost` | string | trimmed, cut to 200 | — |
| `selectedEnvironmentId` | `EnvironmentId` | schema-decoded | — |
| `q` | string | grapheme-bounded to 200 | — |
| `draft` | `"only" \| "hide"` | — | — |
| `review` | `"approved" \| "changes-requested" \| "review-required" \| "none"` | — | — |
| `checks` | `"passing" \| "failing"` | — | — |
| `author` | string | trimmed, grapheme-bounded to 200 | — |
| `labels` | string list | at most 100 candidates read, deduped case-insensitively, each grapheme-bounded to 200, at most 10 kept | — |

`q`, `author` and `labels` are dropped when the URL parser turned them into a
number or boolean (`?q=4089` has no `q`; `?q="4089"` has `q = "4089"`).

Grapheme bounding (`boundPullRequestFilterText`) cuts on an
`Intl.Segmenter` grapheme boundary, so a flag or a joined emoji is never left
half drawn. The port needs the same: cut on a grapheme cluster, not a code unit.

Four keys name the list's scope and are **replaced** in history
(`updateListScope`); the five `selected*`/`repository`/`number` keys name the
open panel and are also replaced, so the back button leaves the page rather than
walking the selection.

`selectedUrl` is consumed once: after the panel opens from it, `updateSearch({})`
drops it so a reload does not reveal the link again.

## Preferences and saved views

`localStorage` key `t3.pullRequests.preferences` holds the last list scope
(`PullRequestListPreferencesSchema`: involvement, state, environmentId,
projectId, host, q, draft, review, checks, author, up to 10 labels, sort). Each
text field is capped at 200 characters by schema.

Saved views live under `t3.pullRequests.savedViews`, list kind `pullRequest`.
The name field's placeholder and the suggested name are both
**"PRs Requesting My Review"** — suggested only when `involvement === "reviewing"`,
otherwise the suggestion is empty. Two views match when their normalized
preferences are equal with labels sorted. Applying a view replaces the whole
list scope (involvement, state, environmentId, projectId, host, q, draft,
review, checks, author, labels, sort) and leaves the selected pull request
alone.

## Component tree

```
SidebarInset                       h 100dvh, min-h 0, overflow hidden, overscroll-y none
└ div                              relative, flex, min-h 0, flex-1
  ├ openPanelControls              only when supported AND the panel is present (see below)
  ├ PullRequestsColumn             the list column
  │ ├ WorkspacePageHeader          52px; see work.md
  │ │ ├ WorkspaceBreadcrumb        condensed or full (below)
  │ │ ├ ExpandableSearch           condensed only
  │ │ └ PullRequestRefreshControl  condensed only
  │ └ div (scroll viewport)        ref = scrollRef
  │   └ WorkspacePageContainer     width="expanded" (max 1152), min-h-full, gap 16
  │     ├ toolbar row              search, sort, filters, saved views, host menu, refresh
  │     ├ div                      -mt-3 h-px w-full   ← the condense marker
  │     └ listBody
  └ RightPanelTabs mode="inline"   only when a surface is open
    └ PullRequestDetailPanel
```

## Header

`PullRequestsColumn` watches the `h-px` marker that sits directly under the
toolbar with an `IntersectionObserver` rooted at the scroll viewport. While the
marker is off screen the header is **condensed**; otherwise it is **full**.

**Full header.** `WorkspaceBreadcrumb` with `aria-label` **"Pull requests
breadcrumb"**, a single item whose `h1` reads **"Pull requests"**. The toolbar
sits in the page body.

**Condensed header.** `WorkspaceBreadcrumb` with `aria-label` **"Pull request
scope"**:

1. `h1` **"Pull requests"** — becomes `sr-only` while the search field is
   expanded, so the search has the width.
2. separator, then a compact state menu, `aria-label` **"Filter by state"**.
3. separator, then a compact involvement menu, `aria-label` **"Filter by
   involvement"**.
4. separator, then a compact host menu, `aria-label` **"Filter by host"** —
   present only when `hostMenuOptions.length > 2` (i.e. more than "All" plus one
   host).

Then, right of the breadcrumb, `ExpandableSearch` and a compact
`PullRequestRefreshControl`.

`ExpandableSearch` shows an icon-only ghost button, `size="icon-sm"`, 16px
`SearchIcon`, `aria-label` **"Search pull requests"**, until it is opened or the
query is non-empty; then it renders the full search field in a `w-56 min-w-24
shrink` box and focuses its `input` on mount. Focus inside it forces it open, so
an Escape that clears the query does not unmount the field; blur closes it.

`PullRequestRefreshControl`: `size="icon-sm" variant="ghost"` condensed,
`size="icon" variant="outline"` in the page body, `aria-label` **"Refresh pull
requests"**, disabled while refreshing, with the spinning `RefreshIcon`.

Two focus hand-offs are deliberate and must be ported:

- **Cmd/Ctrl+F** opens the condensed topbar search, focuses its input and
  selects its text. It is skipped when the event is already defaultPrevented or
  when the active element is inside
  `[role="dialog"], [role="alertdialog"], [role="menu"], [aria-modal="true"],
  dialog[open], [data-keybinding-capture]`, and skipped entirely while the right
  panel is maximized away.
- Typing into the topbar search narrows the list, a short list un-scrolls the
  page, and that dissolves the condensed header and unmounts the very input
  being typed in. An unmount fires no blur, so the column remembers that the
  topbar search held focus and moves focus to the in-flow search field, which
  continues the sentence.

## Toolbar (page body, left to right)

The row is `flex flex-wrap items-center gap-2`. The search field takes
`basis-full` on a narrow column and `flex-1` from the `@lg/pr-list` container
breakpoint.

1. **Search** — `PullRequestSearchInput`, `aria-label` **"Search pull
   requests"**, placeholder **"Search pull requests, or label:bug"**. Field
   height 36 (`sm:` 32). A spinner replaces the leading `SearchIcon` while a
   typed query has not settled or carried rows are being shown. Enter submits;
   a paste submits immediately (`inputType === "insertFromPaste"`); Escape with
   no modifier and a non-empty value clears the draft and the query and
   **stops propagation**, because an Escape that reaches the page leaves it.
   IME composition suppresses both (`isComposing` or `keyCode === 229`).
2. **Sort** — `PullRequestCompactFilterMenu`, outlined, `aria-label` **"Sort
   pull requests"**, trigger label **"Sort"** with `ArrowDownUpIcon` (16px).
   Options, in order: **Merge readiness** (`ListChecksIcon`), **Blocked on me**
   (`UserLockIcon`), **Recently updated** (`ClockIcon`), **Newest shown**
   (`CalendarArrowDownIcon`), **Oldest shown** (`CalendarArrowUpIcon`),
   **Largest shown** (`Maximize2Icon`), **Smallest shown** (`Minimize2Icon`).
3. **Filters** — see below.
4. **Saved views** — `SavedViewsMenu` (see `work.md`).
5. **Host menu** — `PullRequestCompactFilterMenu` with `Plug2Icon`, trigger
   label **"All"**, going icon-only once a host is chosen.
6. **Refresh** — `PullRequestRefreshControl`, full variant, only while the
   header is not condensed.

### Filters menu

Trigger: `Button variant="outline"` with a 16px `ListFilterIcon` and the word
**"Filters"**. When any filter is set, a count pill follows: `rounded-full
bg-muted px-1.5 text-xs text-muted-foreground tabular-nums`. The count adds one
for each of: `state !== "open"`, `involvement !== "all"`, a host, a server, a
project, `draft`, `review`, `checks`, `author`, and **each** selected label.

Popup aligned `end`, side `bottom`. Submenus in order, with separators where
marked:

| Row | Label | Value shown on the trigger | Options |
| --- | --- | --- | --- |
| 1 | **State** | current label | **All**, **Open**, **Closed**, **Merged** |
| 2 | **Involvement** | current label | **All**, **Reviewing**, **Authored** |
| — | separator | | |
| 3 | **Author** | the login, else **"Anyone"** | host-searched picker |
| 4 | **Labels** | **"Any"**, else `<n> selected` | host-searched multi-select |
| 5 | **Draft** | current label | **All**, **Drafts only**, **Hide drafts** |
| 6 | **Review** | current label | **All**, **Approved**, **Changes requested**, **Review required**, **No reviews** |
| 7 | **Checks** | current label | **All**, **Passing**, **Failing** |
| — | separator, only when `hostOptions.length > 2` | | |
| 8 | **Host** | current label | **All** plus one row per host |
| — | separator, only when `serverOptions.length > 2` | | |
| 9 | **Server** | current label | **All servers** plus one row per capable environment |
| — | separator | | |
| 10 | **Project** | current label | **All projects** plus one row per project |

Icons: `LayersIcon` for every "All" row, `PullRequestGlyph.pullRequest` /
`.closed` / `.merged` for the state rows, `EyeIcon` (Reviewing) and
`PenLineIcon` (Authored), `PullRequestGlyph.draft` (Drafts only) and
`EyeOffIcon` (Hide drafts), `CircleCheckIcon` / `CircleXIcon` /
`CircleDashedIcon` / `CircleSlashIcon` for the review rows, `CircleCheckIcon` and
`CircleXIcon` for the checks rows, `UserRoundIcon` on the Author trigger,
`TagIcon` on the Labels trigger, `FolderGit2Icon` or the project's favicon on a
project row, and the provider's icon on a host row. All 14px (`size-3.5`).

A submenu trigger's current value is `text-xs text-muted-foreground`, truncated
at `max-w-32`. Radio rows carry a `MenuRadioItemIndicator` on the right.

**Unavailable options.** A host or project that could not be read is disabled
but keeps pointer events so its tooltip still opens; the row gains a trailing
**"· Unavailable"** and the tooltip carries the host's own detail message, or
**"This host could not be read."** when it gave none. Unavailable projects sort
after available ones.

**Author picker.** A `MenuSearchInput` with placeholder and `aria-label`
**"Search authors"**, autofocused, with a spinner while a search is in flight.
Typed text is trimmed, cut to 100 characters, and debounced **250 ms**; until the
sent text matches the typed text the host's answers are treated as pending, so
stale rows never show. Rows: **"Anyone"** (with `LayersIcon`) first, then the
selected author, then up to 30 more. Each row has the actor avatar, the login
truncated, and, when the author has merges loaded, `<n> merge loaded` /
`<n> merges loaded` in `text-xs text-muted-foreground tabular-nums`. Empty:
**"No authors found"**, or **"Couldn't search authors on the host"** when the
search errored, as a disabled menu item.

**Label picker.** Same search box with **"Search labels"**. Rows are checkbox
items with a 10px dot coloured from the label's own colour (falling back to
`--muted-foreground`), the name truncated, and the count in `text-xs
text-muted-foreground tabular-nums` when non-zero. Selected labels that the
current search does not return are listed first, so a chosen label never
disappears. At most 10 labels are kept. Empty: **"No labels found"** or
**"Couldn't search labels on the host"**.

Both pickers disable the menu's own type-ahead filter
(`FilterProvider filter={null}`) so typing goes to the search box.

## List body states

In precedence order. Only one of the first branches renders; the trailing error
strip and the load-more footer can appear beneath the populated list.

1. **Capability unknown** — `PullRequestListGhost rows={7}` with caption
   **"Loading pull requests…"**.
2. **Not supported** — `PullRequestsUnavailableState` with title **"Pull
   requests unavailable"** and body **"Update your T3 Code servers to browse
   pull requests."** No retry button.
3. **First load** — the same 7-row ghost with **"Loading pull requests…"**.
4. **Error with nothing shown** — `PullRequestsUnavailableState` whose error
   text is `<environment label>: <message>`, using the word **"Environment"**
   when the environment has no label, with a retry button wired to the query's
   retry and disabled while the retry is in flight.
5. **Carried to nothing** — a 7-row ghost with **no** caption, while a previous
   scope's rows are being replaced and nothing is shown yet.
6. **Empty** — `PullRequestListEmptyState`, four variants, below.
7. **Populated** — `PullRequestListGroups`.

Then, independently:

- **Partial failure strip** (error with rows shown): `rounded-lg border
  border-warning/30 bg-warning-surface px-3 py-2 text-xs`, `flex items-center
  justify-between gap-3`, text `<error> Showing the last pull requests
  loaded.`, with an `xs outline` **"Retry"** button.
- **Truncation footer** (the host said there is more and rows exist):
  `flex justify-center py-3 text-xs text-muted-foreground`. While loading more,
  a small spinner and **"Updating pull requests"** (no cursors sent yet) or
  **"Loading more"**. Otherwise, while more can be fetched, an `sm outline`
  button **"Load more pull requests"**, disabled while the query is pending or
  carried rows are showing. When the cap is reached, the sentence **"Narrow your
  search to find more pull requests."**

### Empty states (`PullRequestListEmptyState`)

All four use the `Empty` primitive (max-w 384, see `TOKENS-B.md`) above a
`BranchMark`: a 128×80 SVG (`viewBox 0 0 120 72`) in `--muted-foreground/60`,
2px round-capped strokes — a horizontal line at y 58 in `/30` with a 5px filled
circle at each end at 25% opacity, two curves rising to a node at (60, 32), the
right-hand curve dashed `2 7` in `/50` and the node a 4px unfilled circle in
`/45`. Every state on this page passes `joined={false}`, so the dashed form is
the one that renders.

1. **No projects** (`!projectsKnown || projects.length > 0` is false): title
   **"No projects in this workspace"**, description **"Add a project, and the
   pull requests from its repository appear here."**, and a primary `sm` button
   **"Add project"** with a 14px `PlusIcon` that opens the command palette at
   `add-project`.
2. **Searching**: not an `Empty` at all but `PullRequestListGhost rows={5}` with
   the caption **Searching every host for “`<query>`”**.
3. **Query with no match**: title **Nothing matches “`<query>`”**, description
   **"The hosts were searched for it. Try fewer words, or search by number,
   author or branch."**, then two `sm outline` buttons, centred with `gap-2`:
   **"Clear search"** with a 14px `SearchIcon`, and the refresh button reading
   **"Check again"** or **"Checking..."** while refreshing (disabled then).
4. **Nothing to show**: title **"Nothing under these filters"** when any filter
   is set, else **"No pull requests"**; description **"Widen the state,
   involvement or project filter to see more."** or **"Pull requests from every
   project in this workspace appear here."** Buttons: **"Load more pull
   requests"** / **"Loading..."** when more can be fetched, then the same
   **"Check again"** / **"Checking..."** refresh button.

"Filtered" here means any of: a menu filter, `state !== "open"`,
`involvement !== "all"`, a scoped project, or a host.

The query shown in states 2 and 3 is cut to 48 characters on a grapheme
boundary, trailing space trimmed, with **…** appended.

## Groups (`PullRequestListGroups`)

Outer wrapper `space-y-3`; each group `space-y-0.5`.

With `involvement !== "all"` there is one unlabelled group and no header.
Otherwise rows are partitioned by the viewer: **Authored** first, then **Review
requested**, then **Others**; empty buckets are dropped. A pull request authored
by the viewer goes to Authored even when a review was requested of them.

**Group header**: `flex items-center gap-2 px-3 pb-1 text-xs font-medium
text-muted-foreground/70` — a 14px icon (`PenLineIcon` for authored, `EyeIcon`
for review requested, `UsersIcon` for others, `LayersIcon` as fallback), the
`h2` label, the count in `tabular-nums text-muted-foreground/50`, then a
`Separator` filling the rest (`min-w-2 flex-1`). The count is the full group
size, not the number painted.

**Deferred first paint.** Every row mounts tooltips and action buttons, so the
first commit paints at most **24 rows** across the groups (filling each group in
order), and the full list arrives in a later, lower-priority render. A port
should do the same or paint the list virtualized; what must match is that the
header counts stay the full counts during that first paint.

While a close sweep is in progress the whole group wrapper gets
`**:pointer-events-none`.

## Row (`PullRequestRow`)

Outer `div`: `flex items-center rounded-md`, `content-visibility: auto`,
`contain-intrinsic-block-size: 56.5px`; `bg-accent` when selected, otherwise
`hover:bg-accent/60`. It carries `data-pull-request-stats-key` and
`data-pull-request-key` (both the entry key
`<environmentId>:<host>:<repository>#<number>`), used by the stats observer and
by the close sweep's hit testing.

Inside, a full-width `button` with `PULL_REQUEST_ROW_CLASS` +
`PULL_REQUEST_PAGE_ROW_CLASS` (see `work.md`), `aria-current="true"` when
selected. It reports pointer and focus intent so the detail is prefetched, and
drops the intent on leave or blur only when the other of the two has also gone.

Content, as `PullRequestRowLines` slots:

- **glyph** — `PullRequestRowGlyph` from state, draft flag, mergeability and
  base branch, `mt-0.75 self-start`.
- **number** — `#<number>` in `PULL_REQUEST_ROW_NUMBER_CLASS`. Its own context
  menu (preventDefault + stopPropagation) offers the host-named open action and
  copy entries for the pull request URL.
- **title** — the pull request title.
- **signals** — a 12px private mark in `--muted-foreground` when the repository
  is private; the checks popover when the entry has a checks state; the review
  decision glyph when it has one.
- **status** — the stack popover when the entry belongs to a stack, then
  `PullRequestChangeBreakdownStat` (additions/deletions) in a mono font.
- **meta** — a `@container/pr-row-meta`, in this order: the
  "matched in the description" chip, the provider icon, the author, the
  repository name, the environment label, the label chips.
- **updatedAt** — the relative time, right-aligned.

**Matched-elsewhere chip.** When a query is active and the row's own match score
is at most 10 (i.e. it matched the description rather than the title, number,
author or branch): a pill `flex min-w-6 items-center gap-1 overflow-hidden
rounded-full border border-border/60 px-1 text-3xs` holding a 12px `SearchIcon`,
a screen-reader-only **"matched in the description"**, and the same words
visible from the `@xs/pr-row-meta` breakpoint up. Tooltip: **"Matched in the
description"**.

**Provider icon** shows only when rows come from more than one provider; its
tooltip and `aria-label` are the provider name.

**Environment label** shows only when more than one capable environment is
listed; `min-w-0 max-w-32 truncate`.

**Label chips.** Three slots. The first is always visible; the second from
`@xl/pr-row-meta`; the third from `@3xl/pr-row-meta`. The last visible chip
carries `+<remaining>`, and that overflow count is itself hidden at the
breakpoint where the next chip appears — so the sum shown is always right.

**Row quick actions** (`PullRequestSpeedActions`) sit outside the button, in a
`shrink-0 items-center gap-1 pr-3` group with `role="group"` and `aria-label`
**Quick actions for pull request #`<number>`** (the term follows the provider:
"merge request" on GitLab, "change request" where that is the word). The group is
`display: none` unless **Shift** is held alone (no Cmd/Ctrl/Alt) or an action is
running — so it is invisible in a resting screenshot. Shift state is tracked in
one context so pressing Shift re-renders only the action groups.

Buttons, `size="xs"`, in the order the host allows them:

| Action | Variant | Label | Tooltip | `aria-label` |
| --- | --- | --- | --- | --- |
| close | `destructive-outline` | **Close** | **"Close immediately, or drag across rows to close several"** | **Close #`<n>`** |
| merge | `outline` | **Merge** | **"Merge immediately"**, or **"Open this pull request to merge its stack"** when it is stacked | **Merge #`<n>`** |
| ready | `outline` | **Ready for review** | **"Ready for review immediately"** | **Ready for review #`<n>`** |
| reopen | `outline` | **Reopen** | **"Reopen immediately"** | **Reopen #`<n>`** |

Icons are 12px `PullRequestGlyph.closed` / `.merged` / `.pullRequest` /
`.reopen`; a spinner replaces the icon while the row is busy. Every button is
disabled without source-control write permission, while the row is busy, and
`merge` is disabled outright for a stacked pull request. When no merge method is
available the action fails with **"No merge method is available for this
repository."**

**Close sweep.** A primary-button pointer-down on **Close** starts a drag
sensor (6px threshold) instead of acting at once. As the pointer moves down or
up the viewport, every row between the origin and the pointer that is in the
same group, is open, allows `close`, is not already closing and has no action
pending is marked swept and shown as busy. Releasing closes them as one batch;
**Escape** cancels the sweep (captured ahead of every other Escape scope), and
any change to the list cancels it too.

## Interactions and shortcuts

| Input | Effect |
| --- | --- |
| click a row | opens it in the right panel and writes `repository`, `number`, `selected*` into the search params |
| hover or focus a row | prefetches its detail |
| right-click the `#<number>` | host-named open and copy-link context menu |
| Enter in the search field | submits the query to the hosts |
| paste into the search field | submits immediately |
| Escape in the search field | clears it and stops propagation |
| Escape elsewhere on the page | leaves the page |
| **Cmd/Ctrl+F** | opens and focuses the condensed topbar search |
| `rightPanel.close` | closes the selected tabs, else the active surface |
| `rightPanel.toggle` | opens or closes the panel |
| `rightPanel.toggleMaximized` | maximizes; from a closed panel it opens straight into maximized |
| `thread.copyReference` | copies the open pull request's URL |
| Shift (held) | reveals the row quick actions |
| drag from **Close** | the close sweep |

Shortcuts are resolved from the keybindings atom with `resolveShortcutCommand`
on a **document**-level `keydown`. They are skipped when the event is already
defaultPrevented, while the command palette is open, when a context menu blocks
right-panel commands, and — for close and toggle only — while a type-to-focus
floating layer is mounted.

Copy failures raise an error toast titled **Failed to copy PR link** (or
**"MR"** / **"change request"** per provider) with the thrown message, or **"An
error occurred."** The clipboard-unavailable message is **Clipboard API is
unavailable while copying pull request link.**

`PanelLayoutControls` on this page shows only the right-panel control: no
terminal, no thread panel. Its unavailable tooltip is **"Select a pull request
first"**. While the panel is closed the control strip lives inside the header,
as a no-drag descendant, because app-region hit-testing ignores `z-index`; while
it is open the strip floats at `--workspace-controls-top` /
`--workspace-controls-right` with `z-50` and is hidden while the mobile sidebar
sheet is mounted.

## Right panel

`RightPanelTabs mode="inline"`, `widthStorageKey`
`t3code:pull-request-panel-width`, default width `floor(window.innerWidth / 2)`,
`maximized` from the page's own state. Tab statuses are seeded from the listed
rows (state and draft flag per surface id) so a tab shows the right glyph before
its detail loads. Every add-tab affordance is switched off: the panel only ever
holds pull requests opened from this list. Surface moves go through the right
panel store.

It holds `PullRequestDetailPanel`. On a successful action the panel calls back
with `(action, phase, reply)` and the page applies an **optimistic override**:
the listed row is replaced locally from the reply, the override is reverted if
the host's next list disagrees, and a merge — or any action that is not purely a
state change — triggers a refresh of both the list and the stats.

Tab context-menu commands are wired to the store: activate, close, close
others, close to the right, close all; each one rewrites the selected surface in
the URL, falling back to whatever surface is active afterwards, or to none.

## Data

| RPC tag | Stale | Reads / writes |
| --- | --- | --- |
| `pullRequests.list` | 30 s | the rows. Input: project or projects, host, involvement, state, filters, cursors, `limit` 99. Persisted per scope under `t3.pullRequests.listScope:…`; refreshed by the server's own refresh signal only when no cursors were sent. Replies to actions patch rows in place. |
| `pullRequests.listStats` | 60 s | additions/deletions per row, as its own query because the listing is ~3 s faster without them |
| `pullRequests.filterOptions` | 5 min | the author and label pickers (`kind: "authors" \| "labels"`, optional `query`) |
| `pullRequests.refreshes` | — | the server's refresh counter, which retriggers the list and the stats |
| `pullRequests.runAction` | — | close / merge / ready / reopen, from the row actions and the sweep. Needs the source-control write scope. |

Paging: the first read asks for **99** rows. "Load more" grows the page by 99 up
to **500**, and beyond that only the hosts' cursors continue. Retry reloads only
the environments that failed, so a read still in flight elsewhere is not
restarted.

Projects, environments and hosts come from the workspace's own project and
environment queries; a scoped project id is kept through a reconnect until the
projects arrive, then dropped if it is gone.

## Screenshot-review checklist

1. Resting list with Shift up: **no** row action buttons are visible anywhere.
2. Row height matches `contain-intrinsic-block-size: 56.5px` — two lines, glyph
   top-aligned with the first line.
3. Selected row is `--accent`; the row under the pointer is `--accent/60`; both
   at radius 6.
4. Group headers read **Authored**, **Review requested**, **Others** in that
   order, each with its own icon, the full count in `--muted-foreground/50`, and
   a separator filling the rest of the line.
5. With `involvement` set to Reviewing or Authored there are no group headers at
   all.
6. Filters trigger shows the count pill, and the count rises by one per selected
   label.
7. Filters popup: 10 submenu rows in the documented order, with the Host,
   Server and Project separators where they belong, and Host/Server rows present
   only when there is more than one to choose from.
8. Scroll down: the header condenses, the breadcrumb gains the state,
   involvement and (where applicable) host menus, and the refresh button becomes
   icon-only ghost.
9. Cmd/Ctrl+F in the condensed state expands the topbar search over the `h1`.
10. Each empty state: the dashed branch mark, the right title and description,
    and the right button pair.
11. Searching state is a 5-row ghost captioned **Searching every host for “…”**,
    not an empty state.
12. A long query in the empty-state title is cut at 48 graphemes with an
    ellipsis and no broken emoji.
13. Partial failure: the `--warning/30` bordered strip on `--warning-surface`
    sits **below** the rows with a Retry button, and the rows stay.
14. Truncation footer cycles correctly: spinner + "Updating pull requests" /
    "Loading more", the Load more button, then "Narrow your search to find more
    pull requests." at the cap.
15. Label chips: at the narrowest width one chip with `+n`; at `@xl` two chips
    with the count moved; at `@3xl` three chips.
16. Right panel open: the maximize control appears beside the panel toggle, and
    the panel's remembered width is honoured.
