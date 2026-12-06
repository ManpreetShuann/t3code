# issues

Workspace chrome, row shape, filter controls and shared list states:
[work.md](work.md). Pixels and control primitives: [TOKENS-B.md](TOKENS-B.md).
The right panel itself: [panel-right-tabs.md](panel-right-tabs.md). The issue
detail it holds: [panel-issue-detail.md](panel-issue-detail.md).

## Original files read

- `apps/web/src/routes/_chat.issues.tsx` (route, `validateSearch`)
- `apps/web/src/components/issue/IssuesPage.tsx` (1006 lines, the whole screen)
- `apps/web/src/components/issue/IssueRow.tsx`
- `apps/web/src/components/issue/issuePresentation.tsx` (glyphs, chips, tracker
  marks)
- `apps/web/src/components/issue/IssueListFilterPickers.tsx` (696 lines, the
  Filters menu and its five pickers)
- `apps/web/src/components/issue/issuesSearch.logic.ts`,
  `issueListPreferences.ts`, `issueSavedViews.ts`
- `apps/web/src/components/issue/IssuesPage.browser.test.tsx`
- `packages/client-runtime/src/issueList.ts` (grouping, held pages, cursors)

Route path: `/issues`. Search params are the list preferences plus the panel
selection: `q`, `status`, `who`, `order`, `host`, `label[]`, `issueType[]`,
`states[]`, `assignee`, `assigneeId`, `hideProjects`, and
`selectedEnvironmentId`, `selectedProjectId`, `selectedHost`, `tracker`,
`scope`, `key`. A URL that names all of `tracker`, `scope`, `key` and
`selectedProjectId` opens that issue in the right panel on mount.

## Component tree

```
SidebarInset (workspace area "issues")                      → work.md
└ list column
  ├ WorkspacePageHeader
  │  ├ WorkspaceBreadcrumb  aria-label "Issues breadcrumb"
  │  │   └ current item → h1 "Issues"
  │  ├ spacer (flex-1)
  │  └ PanelLayoutControls   right-panel toggle only,
  │                          unavailable label "Select an issue first"
  └ scroll area
     └ WorkspacePageContainer width="expanded" gap 16
        ├ toolbar   row, wraps, gap 8
        │  ├ PullRequestSearchInput        basis 100% below @lg, then flex-1
        │  │                               (min-w 192)
        │  ├ PullRequestCompactFilterMenu  outlined, icon ArrowDownUp,
        │  │                               fixed label "Sort"
        │  ├ IssueFiltersMenu              outline, ListFilter icon, "Filters"
        │  ├ SavedViewsMenu                kind = issues
        │  ├ FilterMenu                    tracker picker, only with >1 host
        │  └ Button icon outline           aria-label "Refresh issues"
        └ listBody                         one of six states
└ RightPanelTabs (inline, when a surface is selected)
   └ IssueDetailPanel or PullRequestDetailPanel
```

## Toolbar

**Search** — `aria-label` and placeholder both **"Search issues"**. The spinner
shows while the typed value has not yet reached the debounced query (300ms) or
while a non-empty query's listing is pending.

**Sort** — a compact menu with a fixed **"Sort"** label behind a 16px
`ArrowDownUp` icon. Options: **"Recently updated"** (`Clock`, the default) and
**"Newest"** (`CalendarArrowDown`); picking the default drops `order` from the
URL.

**Filters** — an `outline` trigger: a 16px `ListFilter`, the word
**"Filters"**, and, when any filter is off its default, a `rounded-full`
`--muted` pill with `px 6`, `text-xs`, `--muted-foreground`, tabular numerals
holding the count. The count counts a non-`open` state, a non-`all`
involvement, any hidden project, an assignee, and each selected issue type,
status and label.

The popup is bottom-end-aligned and holds, in order:

1. **State** (radio submenu, label context "issue state") — **"Open"**
   (`CircleDot`), **"Closed"** (`CircleCheck`), **"All"** (`Layers`).
2. **Involvement** — a radio submenu with **"Everyone"** (`Users`),
   **"Assigned to me"** (`UserCheck`), **"Opened by me"** (`PenLine`),
   **"Mentioning me"** (`AtSign`). Where any scope is Jira, or the current
   value is already `assigned-or-authored`, it becomes a multi-select checkbox
   submenu instead, whose trigger shows the chosen labels joined by `", "`,
   truncated at 128px. The trigger icon is a 14px `User`.
3. **Projects** (only when there are projects or hidden ones) — trigger icon
   14px `FolderGit2`, value text **"All projects"** or `<n> hidden`. The
   submenu lists a **"Show all"** item, then one checkbox per project; it gains
   its own search field (placeholder and `aria-label` **"Search projects"**)
   past 8 projects, and shows **"No matching projects."** as a disabled item
   when nothing matches.
4. a separator
5. **Labels** — icon 14px `Tag`; value **"Any"**, the one label's name, or
   `<n> labels`. The submenu is a searchable checkbox list (**"Search
   labels"**) with a 10px colour dot per label, capped at 20 selections, paged
   100 at a time; empty reads **"No labels found"**, or **"The labels could not
   be read"** after a failure. A query that is a single word and matches
   nothing is offered as a literal choice.
6. **Issue types** (only where a scope is Jira, or some type is already
   selected) — icon 14px `ListChecks`; value the types joined by `", "` or
   **"Any"**. Submenu search **"Search issue types"**, empty **"No issue types
   found"** / **"The issue types could not be read"**.
7. **Assignee** — icon 14px `User`; value the assignee, the assignee id, or
   **"Anyone"**. Submenu search **"Search people"**, failure **"The people
   could not be read"**, truncation **"More people exist than are listed
   here."**
8. **Status** (same gate as issue types) — icon 14px `CircleDot`; value the
   statuses joined or **"Any"**. Submenu search **"Search statuses"**, empty
   **"No statuses found"** / **"The statuses could not be read"**.

Each picker reads its candidates only while the menu is open, one request per
scope, so closing and reopening the menu refetches.

**Tracker picker** — rendered only when more than one host is in play. The
first option is **"All"** (`Plug2`); then one option per host, labelled with
the host alone when several hosts share a provider name equal to the host, else
`<Provider> (<host>)`, wearing the provider's own icon. A host whose tracker is
not configured is disabled with the tracker's own detail text, or
**"Unavailable"**, as its tooltip. A remembered host that no project uses any
more stays listed so the filter can be taken off.

**Refresh** — an `icon outline` button, `aria-label` **"Refresh issues"**, with
the spinning refresh icon; disabled while the listing is pending. The page also
refreshes itself on the shared live-refresh tick, but never while a listing is
still in flight, which would cancel it.

## List body

Six mutually exclusive states, in the order the page checks them:

1. **Issues unsupported** (no environment advertises the `issues` capability) —
   `PullRequestsUnavailableState` with the title **"Issues unavailable"** and
   the error **"Update this environment's T3 Code server to browse issues."**;
   no Retry.
2. **First load** — `PullRequestListGhost`.
3. **Failed with nothing loaded** — `PullRequestsUnavailableState` with the
   listing's error, a working Retry and the refreshing flag.
4. **Every project hidden** — an `Empty` with the `CircleDot` issue glyph in an
   icon tile, title **"Every project is hidden"**, and an `outline` button
   **"Show all projects"** in its content, which clears `hideProjects`.
5. **No trackers** — an `Empty` with the same glyph, title **"No trackers to
   read"**, description **"Add a project whose remote is on a supported
   tracker."**
6. **Groups** — a column with 24px gaps: the warning strip (see work.md) when
   a refresh failed but rows remain, then one `section` per tracker account.

### A tracker group

```
section  column, gap 4
├ h2   row, items-center, gap 6, nowrap, px 12,
│      text-xs font-medium --muted-foreground
│      ├ provider icon 14px
│      ├ provider name                       (shrink 0)
│      └ "· <host> · <n> project(s)"         (truncates; the host part is
│                                             dropped when it equals the
│                                             lowercased provider name)
├ not-configured sentence     px 12, text-sm --muted-foreground
├ per-project error lines     px 12, text-xs --destructive,
│                             "<project title>: <message>"
├ empty sentence              px 12, text-sm --muted-foreground
├ IssueRow …
└ per-environment "Load more" button
```

The not-configured sentence is the tracker's own detail text, or **"This
tracker cannot be read right now."** when the server gave no detail. The empty
sentence, shown only for a configured tracker with no rows and no errors, is
**"Nothing matches that."** while a query is active, else **"No issues under
these filters."**

**Load more** — a `sm ghost-muted` button aligned to the start of the section,
one per environment that still has cursors for this tracker's host. Its label is
**"Load more"**, **"Loading…"** while this particular button is working, or
**"Retry"** after that environment's continuation failed; the failure message
prints above it in `px 12 text-xs --destructive`. Only one continuation runs at
a time, so every Load more is disabled while one is in flight. Refreshing the
first page re-reads every page that Load more had already reached, so the list
cannot show stale continuations.

### A row (`IssueRow`)

The shared two-line row from [work.md](work.md), filled with:

- **state glyph** — 16px, the tracker's own state name as its `aria-label` and
  tooltip. Open wears the open pull request's green `CircleDot`; a close reason
  other than `completed` wears the draft grey `CircleSlash`; anything else
  wears the merged violet `CircleCheck`.
- **number** — a 14px issue-type glyph followed by the display key, in the
  shared mono number style. The type glyph is drawn only for Jira's stock
  types: epic (`Zap`, violet-500), story (`Bookmark`, green-500), task
  (`SquareCheck`, blue-500), bug (`Bug`, red-500), subtask or sub-task
  (`CornerDownRight`, sky-500); a custom type shows nothing.
- **title** — the issue title.
- **signals** — an `IssueStateChip`: the tracker's own state name in a
  `rounded-full` chip with a 1px `current/25` border, px 6, `leading-4`,
  `font-medium`, in the state's tone.
- **status** — up to three assignee avatars overlapping by 4px with a 1px
  `--background` ring, then the comment count behind a 12px `MessageSquare`
  when it is above zero.
- **meta** — the author (avatar plus login), the tracker icon with its provider
  name for screen readers only (when the list spans more than one tracker or
  host), the scope (when the list spans more than one), the environment label
  (when more than one environment is capable), and up to three label chips,
  which appear only at `@xl` of the row container; a fourth and beyond collapse
  into a `+<n>` suffix inside the third chip.
- **updated at** — the relative update time.

Hovering, focusing or pressing a row prefetches its detail
(`useIssueIntentPrefetch`); leaving without focus cancels the intent. Pressing
a row opens the issue in the right panel and writes the six selection keys into
the URL.

## Interactions and keyboard

- Pressing a row opens the issue panel; pressing the same row again keeps it.
- The right-panel shortcuts (`rightPanel.toggle`, `rightPanel.close`) come from
  the server's keybindings; see work.md for the gating. Closing the panel
  clears the selection from the URL.
- Escape inside the search field clears it without reaching the page.
- `Load more`, the pickers' paging items and the checkbox items all keep their
  menu open.
- Picking a saved view replaces every list key it stores, including explicit
  clears, and leaves the selected issue open.
- The detail panel can open a pull request (a linked PR on the issue) or
  another issue; the first opens a `PullRequestDetailPanel` surface in the same
  panel, the second re-selects through the page's own `selectEntry`, so the URL
  follows.

## Data

| RPC tag | direction | fields |
| --- | --- | --- |
| `issues.list` (via `useIssueList`, one target per environment) | read | input `{ state, involvement, limit: 50, host?, query?, labels?, issueTypes?, states?, assigneeId?, assignee?, sort?, excludeProjectIds? }` → per-scope entries with `projectId`, `tracker`, `host`, `scope`, `key`, `displayKey`, `title`, `state` (`category`, `name`, `closeReason`), `issueType`, `author`, `assignees[]`, `labels[]`, `commentCount`, `updatedAt`, `url`, plus `trackers[]` summaries (`host`, `tracker`, `projectCount`, `configured`, `detail`) and `nextCursors` |
| `issueEnvironment.listPage` | read | the same input plus `cursors`, for one Load more; a failure surfaces as that environment's `moreFailure` |
| issue candidates (labels, statuses, issue types, people) | read, per scope, only while the Filters menu is open | pages of 100 with `hasMore` and `truncated` |
| `primaryServerKeybindingsAtom` | read | resolves the right-panel shortcut labels |
| environments / projects stores | read | the `issues` capability per environment, project titles and favicons for the Projects picker |

Rows are grouped per tracker account by `groupIssues`, so each tracker carries
its own cursors and its own failure. Pages reached by Load more are held in a
page-local atom keyed by the serialised target list, so changing any filter
drops them.

## Checklist

1. One breadcrumb item reading "Issues" and no other header content but the
   right-panel toggle.
2. The toolbar order is search, Sort, Filters, Views, tracker (when several),
   Refresh.
3. The Filters trigger carries a count pill only when a filter is off its
   default.
4. Rows group under a `<provider> · <host> · <n> projects` caption in
   `text-xs`.
5. A tracker that cannot be read says so in place of its rows, and other
   trackers still list theirs.
6. "Load more" sits at the start of its own group and reads "Loading…" then
   "Retry" after a failure.
7. An issue's state chip uses the tracker's own state name, not "Open" or
   "Closed".
8. Jira stock issue types show their coloured glyph before the key; a custom
   type shows none.
9. Label chips appear only on a wide row and collapse to `+n` past three.
10. Hiding every project shows "Every project is hidden" with a "Show all
    projects" button.
11. With no supported tracker the page reads "No trackers to read".
12. Selecting a row paints it `--accent` and opens the right panel at half the
    window width.
