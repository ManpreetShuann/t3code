# `panel-sidebar` — the thread list

Family: SHELL. Read `_TOKENS.md` first. The frame around this (width, collapse,
chrome header, chrome footer) is `chat-layout.md`.

## Originals read

- `apps/web/src/components/Sidebar.tsx` (3957 lines) — the body
- `apps/web/src/components/Sidebar.logic.ts` — partition and section types
- `apps/web/src/components/sidebar/SidebarThreadHeader.tsx` (162)
- `apps/web/src/components/sidebar/SidebarThreadRow.tsx` (2371)
- `apps/web/src/components/sidebar/SidebarListMarkers.tsx`
- `apps/web/src/components/sidebar/SidebarDraftBlock.tsx`
- `apps/web/src/components/sidebar/SidebarProjectFolderHeader.tsx`
- `apps/web/src/components/sidebar/sidebarRowLayout.ts`
- `apps/web/src/components/ui/sidebar.tsx`, `ui/collapsible-section-header.tsx`
- `packages/client-runtime/src/threadRowLayout.ts` — the row layout model
- `apps/web/src/state/queries.ts` (`useThreadSearch`)
- `packages/contracts/src/orchestrationV2.ts` (`ORCHESTRATION_V2_WS_METHODS`)

Route path: none. Mounted by `AppSidebarLayout` on every `_chat.*` route.

## Component tree, top to bottom

```
SidebarFolderDrop                       (drop target for folders dragged from the OS)
├── SidebarChromeHeader                 -> chat-layout.md
├── SidebarContent  class="min-h-full"
│   ├── fixedHeader: div.w-full.shrink-0
│   │   └── SidebarGroup class="z-[1]"   padding 8px
│   │       └── SidebarThreadHeader      search field + project scope + new thread
│   └── ScrollArea  (hidden scrollbars, scroll fade, --fade-size: 12px, viewportTabIndex=-1)
│       └── div[data-sidebar=content]  flex flex-col [overflow-anchor:none]
│           └── SidebarGroup class="flex-1" role=presentation
│               ├── search results  (while searching)
│               │   └── ul#sidebar-thread-search-results role=listbox
│               │       class="flex flex-col gap-px"
│               │       aria-label="Thread search results"
│               ├── or the empty state
│               └── or the thread list
│                   └── ul role=presentation class="relative flex flex-col gap-px"
│                       ├── SidebarDraftBlock          unsent drafts
│                       ├── SidebarDragBoundary        "Pinned" / "Active" (drag only)
│                       ├── SidebarSectionPlaceholder  "Active" / "Settled" (drag only)
│                       ├── SidebarProjectFolderHeader  (folder mode)
│                       ├── SortableThreadRow × n
│                       ├── SidebarSectionHeader       "Working" / "Snoozed" / "Settled"
│                       └── "Show N more" reveal rows
└── SidebarChromeFooter                 -> chat-layout.md
```

`SidebarGroup`: `relative flex w-full min-w-0 flex-col p-[var(--sidebar-content-inset)]`
= 8px padding on all sides. The content wrapper strips the top padding from the
first group when a `fixedHeader` is present, and from any group directly
following another group.

Row gap throughout the list is `gap-px` = 1px.

## The header row (`SidebarThreadHeader`)

Outer: `flex items-center gap-1` (4px).

### Search field

A `focus-within` composite, not a bare input:

`flex h-8 min-w-0 flex-1 items-center gap-2 rounded-md px-2 py-1.5 text-sm
font-medium text-sidebar-muted-foreground` — 32px tall, 6px radius, 8px
horizontal padding, 6px vertical, 8px gap, 14px/20 medium text.

- resting: `text-sidebar-muted-foreground`, transparent background
- hover: `bg-sidebar-row-hover`, `text-sidebar-foreground`
- focus-within: `bg-sidebar-row-hover`, `text-sidebar-foreground`, plus
  `ring-1 ring-inset ring-ring/70`

Contents: a 16px `SearchIcon` in `var(--sidebar-icon-color)`; then a native
`type="search"` input, `min-w-0 flex-1`, styled by `SidebarInput`'s wrapper
rules (`h-auto p-0 font-medium text-sidebar-foreground text-sm leading-normal`,
placeholder `text-sidebar-muted-foreground`).

- placeholder: **"Search"** (translator context `"search field placeholder"`)
- `aria-label`: **"Search threads"**
- `role="combobox"`, `aria-autocomplete="list"`, `aria-expanded` = results
  visible, `aria-controls="sidebar-thread-search-results"` only while visible,
  `aria-activedescendant="sidebar-thread-search-result-{index}"` only while the
  active index is still inside the result count (a shrinking result set must
  never leave it dangling).

While searching, a trailing `Button size="icon-micro" variant="ghost-muted"`
appears: 20px square, 4px radius, 12px `XIcon`, `aria-label` **"Clear thread
search"**. Clearing also refocuses the input.

### Project scope button

`SidebarHeaderIconButton` (a `SidebarMenuButton size="icon"` with
`relative size-7 shrink-0` = 28px square) acting as a `ComboboxTrigger`. Shown
only when there is at least one project.

Its `aria-label`/tooltip is **"Projects"** when nothing is scoped, else
`Projects: {comma-joined display names}`.

Face:

- 2+ scoped projects: two stacked 14px (`size-3.5`) project favicons, the second
  with `-ml-1` (-4px) overlap, `rounded-[25%] bg-sidebar ring-2 ring-sidebar` to
  cut a halo out of the first.
- 1 scoped project: one 16px favicon.
- none: a 16px `FolderIcon`.

Popup: `align="start"`, collision avoidance `{side: "flip", align: "shift"}`,
width `min(288px, var(--available-width))` (`18rem`), `overflow-hidden`. It
refocuses the trigger after a keyboard close only, so a pointer close does not
flash the focus ring and reopen the tooltip.

Popup contents:

- `ComboboxSearchInput`, `aria-label` **"Search projects"**, placeholder
  **"Search projects..."**
- `ComboboxEmpty`: **"No matching projects."**
- `ComboboxList` with `aria-multiselectable`
- first item, value `ADD_PROJECT_SCOPE_ITEM_VALUE`: a 16px `FolderPlusIcon`,
  label **"Add project"** (`min-w-0 truncate text-sm`), and a trailing
  `ml-auto size-7 shrink-0 sm:size-6` spacer that keeps it the same height as a
  project row.
- second item, value `"all"`: label **"All projects"**, a 16px `FolderIcon`
  inside a `ProjectScopeRowIcon`, and the same trailing spacer.
- then one row per project group: the favicon (with group fallbacks) inside
  `ProjectScopeRowIcon`, the display name `text-sm` truncated, an optional
  `ProjectEnvironmentBadge`, and `ProjectRowActions` holding a
  `ProjectPinButton` (when the project can be pinned) and a settings
  `Button size="icon-xs" variant="ghost-muted"` with a 14px `SettingsIcon`,
  `tabIndex={-1} aria-hidden` and `title` = `Project settings for {name}`.

Selection is shown by the icon badge, not by shading the row:
`data-selected` is explicitly cleared and `aria-selected` set by hand, because
Base UI's single-value model would shade exactly one row.

Scope interactions:

- plain pick → that project becomes the only scope
- **Shift+click** or **Shift+Enter** → toggle that project in a multi-scope,
  cancelling Base UI's commit so the search query does not freeze and the popup
  does not close
- `"all"` → clears the scope (`setProjectScopeKeys([])`)
- `"Add project"` → closes the popup and opens the command palette at
  `add-project`
- the thread pin shortcut (default `mod+shift+p`) pins the **highlighted**
  project from inside the search field
- `ContextMenu` key, `Shift+F10`, or right-click on a row → project settings
- any of Ctrl/Alt/Meta held → the key is left alone

### New thread button

A second `SidebarHeaderIconButton`, 28px, `SquarePenIcon`, `aria-label`
**"New thread"**. Disabled when there are no projects at all.

Tooltip is one line, `New thread ({shortcut})` when a shortcut resolves, else
**"New thread"**. When `showNewThreadInProjectHint` (i.e. the new-thread action
would *not* create in the current project), it becomes two stacked lines
(`flex flex-col gap-0.5`, 2px gap), the second in `text-muted-foreground`:
**"New thread in current project: Shift+click ({shortcut})"**, or without the
parenthetical when no shortcut resolves.

Shortcut resolution: `chat.new`, falling back to `chat.newLocal` when
`shouldCreateNewThreadInCurrentProject(false, scopeGroups.length,
projectGroups.length)`.

Both header icon buttons carry an invisible touch pad:
`absolute left-1/2 top-1/2 size-[max(100%,3rem)] -translate-1/2
pointer-fine:hidden` — a 48px minimum hit area on coarse pointers only.

## The row layout model

A sidebar row is not a fixed arrangement. `threadRowLayout.ts` defines 13 item
ids placed across four lines (`top`, `middle`, `bottom`, `hidden`) by a client
setting. Ids are persisted, so none may ever be renamed.

| id | Settings label |
| --- | --- |
| `title` | **"Thread title"** |
| `projectIcon` | **"Project icon"** |
| `projectName` | **"Project name"** |
| `environment` | **"Environment"** |
| `branch` | **"Branch and worktree"** |
| `terminals` | **"Running terminals"** |
| `pullRequest` | **"Pull request"** |
| `issues` | **"Linked issues"** |
| `agents` | **"Provider"** (context: the AI provider running a thread, shown as its logo) |
| `subagents` | **"Running subagents"** |
| `time` | **"Time and status"** (context: how long ago a thread was active, or its status such as Working) |
| `spacer` | **"Spacer"** (context: flexible empty space in a layout) |

`agents` is stored as `"agents"` from before it was named; it is the provider.

Forms (first is default): `environment` and `branch` take `wide` (icon + name)
or `compact` (icon only); `title` takes `truncate` or `wrap`. Everything else has
one look. Stored as `"id"` or `"id:form"`; spacers may repeat, every other id
appears once.

Desktop default layout:

```
top:    projectIcon, projectName, spacer, time
middle: title
bottom: environment:wide, spacer, terminals, subagents, pullRequest, issues, agents
hidden: branch:wide
keep:   (none)
```

Mobile default (kept until someone edits the layout):

```
top:    projectIcon, title:wrap, time
middle: (empty)
bottom: environment:wide, spacer, pullRequest, agents
hidden: projectName, branch:wide, terminals, subagents, issues
keep:   middle, bottom
```

`keepLines` are lines held at full height even when empty, so every card is the
same height.

Flex behaviour per token (`sidebarRowItemFlexClassName`): `spacer` is
`min-w-0 flex-1`; `title` is `min-w-12 basis-0 grow-[100]` (48px floor), plus
`max-w-max` unless it stretches; `projectName` and a `wide`
`branch`/`environment` are `min-w-0 max-w-max basis-0 grow-[100]`; a `compact`
`branch`/`environment` and everything else are `shrink-0`. Text items therefore
split a crowded line evenly and give back what they do not need, while spacers
only get the leftovers.

## Row variants

Four, picked by section and folder mode:

| Variant | Used for |
| --- | --- |
| `card` | sections `active`, `pinned`, `working` outside folder mode |
| `slim` | sections `snoozed`, `settled` |
| `folder` | a row inside a project folder, single line |
| `folder-multiline` | a row inside a project folder, two lines |

### Shared row surface (`rowSurfaceClassName`)

`group/sidebar-row relative w-full cursor-pointer overflow-hidden rounded-md
text-left outline-none select-none focus-visible:ring-2 focus-visible:ring-inset
focus-visible:ring-ring` — 6px radius.

Backgrounds, in priority order:

| State | Surface | Text |
| --- | --- | --- |
| active (route) | `bg-sidebar-row-active`, plus `light:ring-1 ring-inset ring-sidebar-border/70` | `text-sidebar-foreground` |
| selected, or mid action sweep | `bg-sidebar-row-selected`, same light ring | `text-sidebar-foreground` |
| has an unsent draft | `bg-warning/4`, hover `bg-warning/8` | `text-sidebar-foreground` |
| receding (settled/snoozed) | transparent, hover `bg-sidebar-row-hover` | `text-sidebar-muted-foreground/75`, hover `text-sidebar-foreground` |
| otherwise | transparent, hover `bg-sidebar-row-hover` | `text-sidebar-foreground` |

Extra: a receding row whose status is `preparing` or `working` sits at
`opacity-70`, rising to 1 on hover or focus-within, with the transition disabled
under `motion-reduce`. A file dragged over the row adds
`ring-1 ring-inset ring-primary/70` and, unless already active or selected,
`bg-sidebar-row-hover`. While being dragged by dnd-kit the row becomes
`bg-sidebar` with a `to-b` gradient from and to `sidebar-row-active`,
`opacity-100` and `shadow-lg`, and its `<li>` gains `relative z-20`.
An `unsettle`-action row that is not active forces every descendant that is not
inside `.live-activity-focus` to `text-secondary-label`.

### `card` geometry

`<li>`: `list-none py-0.5 [content-visibility:auto]` — 2px vertical padding, and
`containIntrinsicSize: auto {cardHeight}`.

Inner: `relative z-10 px-(--sidebar-row-content-inset) py-(--sidebar-content-inset)`
= 10px horizontal, 8px vertical, with height `h-(--sidebar-card-height)` (or
`min-h-` when the title grows).

Card height, from `sidebarCardHeightRem` — summed in px at the 16px default, then
set in rem so the card grows with the interface font size:

```
16                                  // the 8px top + 8px bottom padding
+ 20                                // the top line
+ (middle folds ? 0 : 24)           // the title line
+ (bottom folds ? 0 : titleLine === "bottom" ? 22 : 18)
+ (reserves a wrapped title ? 20 : 0)
```

With the desktop default (nothing folds, title on `middle`): 16 + 20 + 24 + 18 =
**78px**. A wrapped title that does not grow adds 20 → 98px.

Line boxes inside a card: the top line is `flex min-w-0 gap-1.5` (6px) and
`h-5 items-center` (20px), or `h-10 items-start` (40px) when the title wraps on
the top line. The meta (bottom) line is
`mt-0.5 flex min-h-4 min-w-0 items-center gap-1.5 overflow-x-clip
text-secondary-label text-xs` — 2px top margin, 16px minimum height, 6px gap,
12px/16 text in `--secondary-label`, clipped horizontally only (a badge may
reach below its icon). With the title on the bottom line it becomes `h-5`, or
`min-h-5 items-start` / `h-10 items-start` when that title wraps.

### `slim` / `folder` geometry

`<li>`: `list-none [content-visibility:auto] [contain-intrinsic-size:auto
--spacing(9)]` = a 36px hint, raised to `--spacing(13.5)` = 54px for a
`folder-multiline` row that has a meta line.

Row: `flex h-9 items-center gap-2.5 px-2.5` — 36px tall, 10px gap, 10px
horizontal padding. `folder-multiline` instead uses
`flex flex-col justify-center px-2.5 py-1.5` (6px vertical) with the title line
as `flex h-6 min-w-0 items-center gap-2.5` (24px).

A row inside a folder adds `ps-9` (36px inline-start padding) so its title lines
up with the folder name past the folder's chevron and icon, and it draws no
project favicon of its own.

Outside a folder, the leading favicon is 16px inside
`flex shrink-0 items-center transition-opacity`; when the row is neither active
nor an `unsettle` row it sits at `opacity-40 grayscale`, going to full colour on
row hover or focus-within.

### The trailing slot

`relative ml-auto flex h-6 min-w-8 shrink-0 items-center justify-end` — 24px
tall, 32px minimum width, right aligned. It holds the relative time
(`inline-flex justify-end tabular-nums text-secondary-label`), which fades out
on hover (`group-any-hover/sidebar-row:opacity-0`) unless the thread has just
woken. Snooze and Settle buttons are wider than the time, so they take its place
rather than covering the title; while hidden they must not take clicks. The slot
is `hidden` during an action sweep.

`any-hover` is this repo's own variant (`index.css:17-24`): `@media (any-hover:
hover) { &:hover }`, so a secondary pointer reveals row actions on a
touch-primary device.

### Drag destination badge

Replaces the trailing slot while the row is dragged or sweeping:
`pointer-events-none ml-auto inline-flex h-5 shrink-0 items-center gap-1
rounded-sm border border-primary/40 bg-primary/10 px-1.5 text-2xs font-medium
text-primary` — 20px tall, 4px radius, 6px padding, 11px text, `role="status"`.
The verb comes from `dropVerbBadge[verb]` where the verb is the resolved drop
verb while dragging, `"wake"` for an `unsnooze` sweep, else the sweep action.

## Sections and markers

`SidebarSection = "pinned" | "active" | "working" | "snoozed" | "settled"`
(`Sidebar.logic.ts:205`).

### Drag boundaries — `pinned-header`, `pinned-divider`

A zero-height marker, `pointer-events-none relative mx-0.5 -mb-px h-0`, visible
only while a drag is in progress. Its label floats in
`absolute inset-x-2 top-1 flex h-4 items-center gap-2` (16px tall, 8px inset,
4px from the top), as `shrink-0 text-xs font-medium` plus a 1px rule filling the
rest. Tone: `text-primary` + `bg-primary/50` when it is the drop target, else
`text-sidebar-foreground/80` + `bg-sidebar-foreground/25`.

Labels: **"Pinned"** and **"Active"**, both with translator context
`"sidebar section"`.

### Section placeholders — `active-placeholder`, `settled-placeholder`

Also zero height (`relative mx-0.5 -mb-px h-0`), and also drag-only. The hint is
`absolute inset-x-0 top-0 flex h-9 items-center justify-center rounded-md border
border-dashed border-sidebar-foreground/25 text-xs text-sidebar-foreground/80` —
a 36px dashed box, 6px radius, centred 12px label. As the drop target it becomes
`border-primary/40 bg-primary/5 text-primary`.

Labels **"Active"** / **"Settled"**. `transition: none` for placeholders (a
transform-driven one would fight dnd-kit).

The hint shows only when a drag is active **and** the section is empty, or the
drag's source is that section, it holds exactly one thread, and the target is
somewhere else. The settled placeholder scrolls itself into view when it is the
target, but only then — revealing on every drag scrolls the list out from under
the pointer.

### Collapsible shelf headers — `working-header`, `snoozed-header`, `settled-header`

Marker `<li>`: `relative mx-0.5 h-8` (32px). The first visible shelf gets
`mt-auto`, which pushes the shelves to the bottom of the list: `working-header`
always; `snoozed-header` when there are no working threads;
`settled-header` when working + snoozed are both empty.

`CollapsibleSectionHeader`: `flex h-8 w-full cursor-pointer items-center gap-2
rounded-md px-2 text-left text-xs font-medium`, focus ring
`ring-2 ring-inset ring-ring/70`. Contents: the truncated label; a 1px rule
`h-px min-w-2 flex-1` that is made `invisible` when a count is present (a header
with a trailing count drops its rule so it does not read as a leader); the count
as `font-normal tabular-nums`; then a 12px `ChevronDownIcon` rotated `-90deg`
while collapsed, with a transform transition.

Tones: `muted` → label `text-sidebar-muted-foreground`, rule
`bg-sidebar-border/50`; `emphasized` (while a drag is running) → label
`text-sidebar-foreground/80`, rule `bg-sidebar-foreground/25`; `accent` (drop
target) → `text-primary` / `bg-primary/50`.

Labels: **"Working"**, **"Snoozed"**, **"Settled"**, all with context
`"sidebar section"`. Counts are the full section counts, not the visible ones.

Expansion persists to localStorage:
`t3code:sidebar:working-expanded`, `t3code:sidebar:snoozed-expanded`,
`t3code:sidebar:settled-expanded`. Collapsed, a shelf still renders the route
thread alone (`routeThreadOnly`), so the open thread never disappears from the
list.

### Reveal rows

`flex h-9 w-full cursor-pointer items-center gap-2.5 rounded-md px-2.5 text-left
text-sm text-sidebar-muted-foreground hover:bg-sidebar-row-hover
hover:text-sidebar-foreground aria-disabled:cursor-default` — 36px, 10px gap and
padding, 14px text. Leading 16px `ChevronDownIcon`, rotated 180° for "Show less".
A plus would read as "add", so revealing uses a chevron.

Folder reveal (`data-sidebar-row="{folderRow}:more"`): **"Show {n} more"**
(plural, same text for one and other) or **"Show less"**.

Settled tail (`data-sidebar-row="settled:more"`, parent `shelf:settled`), shown
while the settled shelf is expanded and some are hidden:

- loading: **"Loading"**, with `aria-disabled` and the click ignored
- failed: **"Could not load older threads. Retry"**
- otherwise: **"Show {n} more"** where n is `min(hiddenSettledCount, 25)`

Paging constants: `SETTLED_TAIL_INITIAL_COUNT = 10`,
`SETTLED_TAIL_PAGE_COUNT = 25`, `FOLDER_PREVIEW_COUNT = 6`. A failed page was
already counted when first asked for, so a retry does not grow the tail again.

### Drag range padding

While a drag is live, the list's `::after` adds
`absolute inset-x-0 -bottom-30 h-px` (a 1px strip 120px below the list) so the
projected rows (two boundary labels, two hints) extend the scroll range. Without
it the range shrinks as the target changes, which clamps `scrollTop` and flips
the target under a still pointer.

## Draft rows (`SidebarDraftBlock`)

`<li class="list-none py-0.5">`, inner
`relative z-10 h-(--sidebar-card-height) px-(--sidebar-row-content-inset)
py-(--sidebar-content-inset)` — same 10px/8px insets as a card. Height is
`max(threadCardHeight, 60px)`: as tall as a thread card with something on every
line, never shorter than the draft's own two lines.

Top line `flex h-5 min-w-0 items-center gap-1.5` (20px, 6px gap):

- a 12px `SquarePenIcon` in `text-warning-foreground`
- the project favicon, 16px
- the project name: `min-w-0 flex-1 truncate text-xs font-medium
  text-secondary-label`
- a discard button, `aria-label` **"Discard draft"**, label **"Discard draft"**,
  12px `XIcon`, `inline-flex cursor-pointer items-center rounded-md
  bg-transparent px-1 text-muted-foreground opacity-0 transition-opacity
  hover:text-foreground` — invisible and click-through until row hover or its own
  focus-visible
- an optional `JumpHintBadge`

Second line: `mt-0.5 truncate text-start text-sm font-medium text-foreground/90`,
with `dir` set from `markdownProseDirection(preview)`.

Preview text, in order: the prompt preview; else the terminal label when there
are no attachments; else **"{n} attachment"** / **"{n} attachments"**.

Accessible name is built by `resolveSidebarRowAccessibility` with status label
**"Unsent draft"**.

A separator `<li>` between the draft block and the threads:
`mx-2.5 my-1.5 h-px list-none bg-sidebar-border/60` — 1px, 10px inset, 6px
margin.

Keys targeting the nested discard button belong to the button, so the row's
`keydown` must not `preventDefault` there or it swallows Space's synthesized
click.

## Search results

While `isSearchingThreads` and there is at least one match: a `role="listbox"`
`<ul>`, `gap-px`, `aria-label` **"Thread search results"**, holding
`SidebarSearchResultRow`s. The row is a 36px-minimum card
(`flex min-h-9 w-full cursor-pointer items-center gap-2.5 rounded-md px-2.5
py-1 text-left text-sm`), highlighted or route-active →
`bg-sidebar-row-active text-sidebar-foreground`, else
`text-sidebar-muted-foreground/75` with hover `bg-sidebar-row-hover`.

Inside: the 16px favicon (greyed to `opacity-40 grayscale` for a settled,
non-active, non-highlighted result); then a column holding a line of
`flex min-w-0 items-center gap-2.5` with the title (`min-w-0 flex-1 truncate`,
`font-medium` unless settled, in `text-secondary-label/70` when settled and
quiet, going `text-foreground` on hover), a `ThreadSearchPullRequestNumber`, and
the relative time (`min-w-8 shrink-0 text-right text-xs
text-muted-foreground/55 tabular-nums`); then, when present, a
`ThreadSearchMatchExcerpt` with the match's source, snippet and query.

While searching with no matches, a `role="status"` `<p>`:
`px-2 py-6 text-center text-xs text-sidebar-muted-foreground` (8px horizontal,
24px vertical, 12px text), reading:

- pending: **"Searching thread messages…"**
- failed: **"Couldn't search thread messages"**
- otherwise: **"No threads found"**

`failed` is distinct from empty on purpose: no environment could run the search,
so an empty result is not "no matches".

Search gating (`state/queries.ts:114-170`):

- query trimmed, capped at `THREAD_SEARCH_QUERY_MAX_LENGTH = 200`, trimmed
  again — a pasted wall of text searches by its start rather than failing
- debounced `THREAD_SEARCH_DEBOUNCE_MS = 120`
- a message search needs at least one token of 3+ letters; when any older
  settled thread exists, a title search runs from 2 characters
- results from fast environments show without waiting for a slow one; shown rows
  stay mounted until newer results replace them

## Empty states

The all-empty branch fires when not searching, no project folders, no visible
drafts, pinned + active + working + snoozed all zero, and either nothing settled
or the view is project-scoped.

Container: `flex flex-col items-center gap-2 px-2 py-6 text-center text-xs
text-muted-foreground/60` — 8px gap, 8px horizontal, 24px vertical, 12px text at
60% muted.

1. **No projects at all**: **"No projects yet"**, then a button
   `inline-flex cursor-pointer items-center gap-1.5 rounded-md border
   border-sidebar-border px-2.5 py-1 text-2xs font-medium
   text-sidebar-muted-foreground transition-colors hover:bg-sidebar-row-hover
   hover:text-sidebar-foreground` (6px radius, 10px/4px padding, 11px text) with
   a 12px `PlusIcon` at `-mx-0.5` and the label **"Add project"**. It opens the
   command palette at `add-project`.
2. **Scoped to projects**, four strings by count and whether anything is settled:
   - settled > 0, many projects: **"No active threads in these projects"**
   - settled > 0, one project: **"No active threads in {project}"**
   - settled == 0, many: **"No threads in these projects yet"**
   - settled == 0, one: **"No threads in {project} yet"**

   Then the same button shape with the label **"Show all projects"**, which
   clears the scope.
3. Otherwise: **"No threads yet"**, no button.

## Interactions

### Row

- click → open the thread (`handleThreadClick`); double-click → `handleDoubleClick`
- `Enter` / `Space` → activate; a row is `role="button" tabIndex={0}` with
  `aria-label` from `resolveSidebarRowAccessibility` and `aria-current` when active
- right-click or `ContextMenu` / `Shift+F10` → the thread action menu
- rename in place: `onStartRename` / `onRenameTitleChange` / `onCommitRename` /
  `onCancelRename`. An empty commit raises the warning toast **"Thread title
  cannot be empty"**; a failure raises **"Failed to rename thread"** with the
  thrown message or **"An error occurred."**
- drag to reorder or to move between sections (dnd-kit `SortableContext` with
  `sidebarSortingStrategy`). Dragging is disabled while the row is being renamed,
  while the row is not in `draggableThreadKeys`, or while an optimistic drop is
  pending. Auto-scroll is off during a context drag.
- pointer enter / leave / down prefetch the thread's intent
  (`useThreadIntentPrefetch`)
- a file or folder dropped on a row calls `onFileDropThreads`
- `aria-busy` while the title is being regenerated, plus an `sr-only`
  `role="status"` reading **"Regenerating title"** and an `ActivityShimmerOverlay`
  over the title

### Row-level actions and their failure toasts

Every one is an optimistic action with a toast on failure; the description is the
thrown message or **"An error occurred."**

| Action | Toast title |
| --- | --- |
| settle | **"Failed to settle thread"** |
| un-settle | **"Failed to un-settle thread"** |
| wake (unsnooze) | **"Failed to wake thread"** |
| snooze | **"Failed to snooze thread"** |
| pin | **"Failed to pin thread"** |
| unpin | **"Failed to unpin thread"** |
| reorder active | **"Failed to reorder active threads"** |
| reorder pinned | **"Failed to reorder pinned threads"** |
| copy path | **"Failed to copy path"** |
| copy branch | **"Failed to copy branch"** |
| copy thread id | **"Failed to copy thread ID"** |
| create thread | **"Could not create thread"** |
| turn into project | **"Could not turn thread into a project"** |
| auto-settle toggle | **"Failed to update auto-settle"** |
| archive | **"Failed to archive thread"**, or **"Thread archived, but navigation failed"** |
| delete | **"Failed to delete thread"** |
| delete many | **"Failed to delete threads"** |
| snooze many | **"Failed to snooze threads"** |

A thread with no workspace path raises `title` **"Path unavailable"**,
`description` **"This thread does not have a workspace path to copy."**
Creating a project from a thread raises the success toast **"Project created"**.

### Confirmations

- archive: `api.dialogs.confirm(` **`Archive thread "{title}"?`** `)`
- delete one: **`Delete thread "{title}"?`** with the body **"This permanently
  clears conversation history for this thread."**
- delete many: a plural title with the body **"This permanently clears
  conversation history for these threads."**

### Multi-select bulk menu

Labels carry counts: **"Settle ({n})"**, **"Snooze ({n})"** with a nested
**"Custom…"**, **"Mark unread ({n})"**, **"Delete ({n})"**.

### Project folder menu

`{id: "new-thread", label: "New thread"}`, `{id: "copy-path", label: "Copy path"}`,
then either `{id: "unpin", label: "Unpin project", icon: "pin-off"}` or
`{id: "pin", label: "Pin project", icon: "pin"}`, then
`{id: "project-settings", label: "Project settings", icon: "settings"}`.

### Keyboard shortcuts reaching this panel

From `_TOKENS.md`'s table: `mod+b` toggle, `mod+n` / `mod+shift+o` `chat.new`,
`mod+shift+n` `chat.newLocal`, `mod+alt+n` `chat.newWithoutProject`,
`mod+shift+[` / `mod+shift+]` previous/next thread, `mod+shift+s`
`thread.settle`, `mod+shift+p` `thread.pin`, `mod+z` `thread.undo`,
`mod+1`…`mod+9` jump to the nth listed thread (desktop only, and only while the
model picker is closed). Jump hints render as `JumpHintBadge`s in the trailing
slot, shown only while `showJumpHints`.

Row-to-row keyboard traversal uses a tree built from `data-sidebar-row` and
`data-sidebar-parent` attributes: `shelf:working`, `shelf:snoozed`,
`shelf:settled` for shelf children, and `sidebarFolderRowId(projectKey)` for
folder children.

## Data

### RPC tags (`ORCHESTRATION_V2_WS_METHODS`, `packages/contracts/src/orchestrationV2.ts:4293+`)

| Tag | Read for |
| --- | --- |
| `orchestration.subscribeShell` | the thread shells that fill the whole list |
| `orchestration.searchThreads` | the search result rows (via `threadSearch` atom family) |
| `orchestration.getOlderSettledThreads` | the settled tail's pages |
| `orchestration.getThreadTitles` | titles for rows the shell did not carry |
| `orchestration.dispatchCommand` | every write: settle, unsettle, snooze, unsnooze, pin, unpin, reorder, rename, archive, delete |
| `orchestration.launchThread` | new thread from the header or a folder |

### Fields read per thread (`EnvironmentThreadShell`)

`environmentId`, `id`, `projectId`, `title`, `pinnedAt`, `snoozedUntil`,
`archivedAt`, plus whatever `isThreadWorking`, `effectiveSnoozed`,
`activeThreadSortKey`, `sortSettledThreads` and `threadWokeAt` consume
(status, last send time, wake time).

### Stores and atoms

`useProjects`, `useVisibleThreadShells`, `readThreadShell`,
`useAllEnvironmentShellsBootstrapped` (`state/entities`);
`environmentProjects`, `projectDisplayNameByKey`, `projectByKey`;
`usePrimaryEnvironmentId`, `environmentLabelById`, `environmentMachineById`,
`environmentServerConfigsAtom` (`state/environments`, `state/server`);
`primaryServerKeybindingsAtom`; `useOlderSettledShelf` +
`useOlderSettledShelfGrowth` (`state/olderSettledShelf`); `useSidebarDrafts`,
`useComposerDraftStore`; `useClientSettings` for
`sidebarWorkingShelfEnabled`, the row layout, `timestampFormat` and
`environmentIdentificationMode`; `providerEntriesByEnvironment`;
`threadSelectionStore`; `threadRepositoryPinsStore`;
`createInboxReturnTracker()`.

### Client settings that change the layout

- `sidebarWorkingShelfEnabled` — the Working shelf exists only when true **and**
  folder mode is off; folders already separate the work.
- the stored row layout (`StoredSidebarRowLayout`) — lines, order and forms.
- `timestampFormat` — how the trailing time reads.
- project folder mode, which switches `card` rows to `folder` rows and moves
  active threads under folder headers.

## Checklist

1. Header strip: 32px search field with a 16px leading icon, a 28px scope
   button, a 28px new-thread button, 4px between them.
2. Search field hover and focus-within both paint `--sidebar-row-hover`; focus
   adds a 1px inset ring. The clear button appears only once there is a query.
3. Scope button face: one 16px favicon for one project, two 14px favicons
   overlapped by 4px with a 2px sidebar-coloured ring for two or more, a folder
   icon for none.
4. Scope popup is 288px wide (or the available width), lists "Add project",
   "All projects", then projects; selection is shown by the icon badge, never by
   a shaded row.
5. Shift+click in the popup toggles a project without closing it or clearing the
   search query.
6. Default row card is 78px tall with 10px horizontal and 8px vertical insets;
   row gap is 1px.
7. Default row content, top line: project icon, project name, spacer, time;
   second line: title; third line: environment, spacer, terminals, subagents,
   PR, issues, provider. Branch is hidden.
8. The trailing time fades out on hover and is replaced in place by Settle and
   Snooze, which never cover the title.
9. Settled and snoozed rows are 36px slim rows with a 40%-opacity greyscale
   favicon that colours on hover.
10. Shelf headers are 32px with a 12px medium label, a 1px rule that disappears
    when a count is shown, the count in tabular numerals, and a chevron rotated
    -90° while collapsed.
11. The first shelf is pushed to the bottom of the list by `mt-auto`.
12. A collapsed shelf still shows the currently open thread.
13. Shelf expansion, sidebar width and sidebar open state all survive a restart,
    as three separate keys.
14. During a drag: zero-height "Pinned"/"Active" boundary labels with a 1px rule,
    a 36px dashed placeholder box for an empty section, and the drop target
    recoloured to `--primary`.
15. Dropping cannot be lost by the list resizing under a still pointer (the
    120px `::after` scroll pad).
16. Searching shows a listbox with `aria-activedescendant` tracking the active
    index, and never points it past the end of a shrinking result set.
17. "No threads found", "Searching thread messages…" and "Couldn't search thread
    messages" are three distinct states.
18. Empty sidebar with no projects: "No projects yet" plus an 11px bordered "Add
    project" pill; scoped-and-empty gives one of four sentences plus "Show all
    projects".
19. Draft rows are at least 60px, warning-tinted, with a 12px pen icon and a
    discard button that only appears on hover or keyboard focus.
20. `mod+1`…`mod+9` jump to listed threads and the matching jump badges appear in
    the trailing slot.
