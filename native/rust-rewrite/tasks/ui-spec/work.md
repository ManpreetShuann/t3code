# work — the shared workspace page shell (WORK family)

The four WORK routes (`/issues`, `/pull-requests`, `/usage`, `/workflows`) are
full-height workspace pages, not settings pages. They share the chrome, the
filter controls and the list-row shape described here. Each page spec references
this file instead of repeating it. Pixels and control primitives:
[TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/components/WorkspacePageHeader.tsx`
- `apps/web/src/components/WorkspacePageContainer.tsx`
- `apps/web/src/components/WorkspaceBreadcrumb.tsx`
- `apps/web/src/components/ui/sidebar.tsx` (`SidebarInset`)
- `apps/web/src/components/chat/PanelLayoutControls.tsx`
- `apps/web/src/components/pullRequest/PullRequestListRow.tsx`
- `apps/web/src/components/pullRequest/PullRequestListFilters.tsx`
  (`PullRequestSearchInput`, `PullRequestFilterOptionIcon`)
- `apps/web/src/components/pullRequest/PullRequestCompactFilterMenu.tsx`
- `apps/web/src/components/pullRequest/PullRequestGhosts.tsx`
- `apps/web/src/components/pullRequest/PullRequestsUnavailableState.tsx`
- `apps/web/src/components/SavedViewsMenu.tsx`
- `apps/web/src/index.css` (the `--workspace-*` custom properties)

## Frame

```
SidebarInset  h 100dvh, min-h 0, overflow hidden, no overscroll
└ div  relative, row, min-h 0, flex-1
  ├ list column  @container, column, min-h 0, min-w 0,
  │              overflow-x hidden, --background
  │  ├ WorkspacePageHeader
  │  └ scroll area   `topbar-scroll-fade`, scrollbar gutter on both sides,
  │                  min-h 0, flex-1, overflow-y auto
  │     └ WorkspacePageContainer
  └ RightPanelTabs   (only when a surface is selected; see panel-right-tabs.md)
```

`WorkspacePageHeader` is a header of exactly `--workspace-topbar-height` (52px;
in a Window-Controls-Overlay build `max(40px, titlebar-area-height)`), a row
with 12px gaps, padded `--workspace-gutter-start` / `-end` (12px, `sm:` 20px,
plus the safe-area inset). In Electron the whole header is a drag region and
`reserveNativeControls` adds `--workspace-native-controls-inset` on the right;
the WORK pages pass `reserveNativeControls={!rightPanelOpen}`. Padding
transitions with `--panel-animation-duration` when panel animations are on.

`WorkspaceBreadcrumb` is a `nav` with the page's own `aria-label`, holding an
`ol` row with 8px (`sm:` 12px) gaps at `text-sm`. The current item carries
`aria-current="page"` and its text truncates.

`WorkspacePageContainer` is a centred column, `gap-6` = 24px, px 20 (`sm:` 24),
pt 24, pb 48; width `readable` = 896 (`max-w-4xl`), `wide` = 1024, `expanded` =
1152. The list pages use `expanded` and override the gap to 16px.

Header controls sit in a `[-webkit-app-region:no-drag]` row with 4px gaps marked
`data-workspace-titlebar-controls`, holding `PanelLayoutControls`. On the list
pages every control but the right-panel toggle is switched off, and the toggle's
unavailable tooltip is the page's own ("Select an issue first").

## List rows (`PullRequestListRow.tsx`)

Every WORK list row is the same two-line button, used by both `IssueRow` and
`PullRequestRow`:

```
div   row, items-center, radius 6, content-visibility auto,
      intrinsic block size 56.5px
      selected: --accent background and `overflow-anchor: none`
      otherwise hover: --accent at 60%
└ button  full width, row, items-center, gap 8, py 4, pr 4, text-left,
          flex-1, cursor pointer, px 12, py 10,
          focus-visible: 1px inset --ring ring, no outline
  ├ state glyph   16px, shrink 0 (a 16px-wide column when it stacks a sub-glyph)
  └ PullRequestRowLines  (min-w 0, flex-1)
     ├ line 1  row, items-center, gap 6
     │   ├ number   shrink 0, font-mono, text-xs, tabular-nums,
     │   │          --muted-foreground
     │   ├ title    min-w 0, truncate, text-sm
     │   ├ signals  shrink 0, row, gap 4, text 11px   (right of the title)
     │   └ status   margin-left auto, shrink 0, row, gap 6, text 11px
     └ line 2  row, items-center, gap 6, overflow hidden, text 11px,
               --muted-foreground
         ├ meta        the page's own chips
         └ updated at  margin-left auto, shrink 0, nowrap, tabular-nums,
                       a relative time
```

`PullRequestRowAuthor` is an avatar (14px) plus the login, truncated, with a
shared tooltip reading `<name> (@<login>)` when the display name differs, else
the login alone; a missing actor reads `ghost`.

`PullRequestRowBranches` renders `<head> → <base>` in `font-mono` with middle
truncation, the base capped at 45% of the width.

## Shared list states

**Loading** — `PullRequestListGhost`: a `role="status"` block whose
`aria-label` is the page's caption ("Loading pull requests" by default), holding
7 rows (configurable) in a `skeleton`-animated group with 2px gaps. Each row is
a `[auto minmax(0,1fr) auto]` grid, radius 6, px 12, py 10: a 16px circle, two
stacked bars (16px and 14px tall at rotating widths), and two right-aligned
bars (48px and 64px wide). An optional caption sits above the animation, px 12,
pb 4, `text-xs font-medium --muted-foreground`, so it stays readable.

**Error or unsupported** — `PullRequestsUnavailableState`: a centred `Empty`
that scrolls, with the pull-request glyph in an icon tile, the title (default
"Could not load pull requests"), the error as its description, and up to two
`outline sm` buttons: **"Retry"** with the spinning refresh icon (disabled and
`aria-busy` while refreshing) and an "open on the host" button with a 14px
`ExternalLink` icon and the caller's own label, rendered as an `<a
target="_blank" rel="noopener noreferrer">` whose click is intercepted and sent
through the app's own link opener.

**A partial failure with rows to show** — a warning strip above the list:
radius 8, 1px `--warning/30` border on `--warning-surface`, px 12, py 8,
`text-xs`, `justify-between`, gap 12: `<error> Showing the issues that loaded.`
and an `xs outline` **"Retry"** button.

## Shared filter controls

**`PullRequestSearchInput`** — an `InputGroup` that grows to fill its row, with
the input forced to h 36 (`sm:` 32). Its addon is a `Search` icon, replaced by a
spinner while the query is in flight. `role="searchbox"`, with the page's own
`aria-label` and placeholder. Enter submits; a paste submits immediately;
Escape clears the field and stops propagating, so the page's own Escape handler
does not also fire, but only when the field is non-empty and no modifier is
held. While focused the field keeps its own draft, so a slow listing cannot
overwrite what is being typed.

**`PullRequestCompactFilterMenu`** — a radio menu whose trigger is either an
`outline` button (`icon`-sized when `iconOnly`) or a `ghost-muted sm` button.
With a `triggerLabel` it shows that fixed label behind an icon; otherwise it
shows the current option's label, truncated, with a 12px `ChevronDown` at 70%
opacity. `aria-label` is `<label>: <current option>`. The popup is
bottom-start-aligned; each radio item shows the option's icon and label, and an
unavailable option is disabled but still hoverable so its reason shows in a
right-side tooltip.

**`FilterMenu`** (issues' tracker picker) — the same shape with an `outline`
trigger that always shows the current option's icon and label.

**`SavedViewsMenu`** — an `outline` trigger: a 16px `Bookmark`, the selected
view's name truncated at 160px or **"Views"**, an `*` with `aria-label`
**"Modified view"** when the live filters differ from the saved view, and a
12px `ChevronDown`. `aria-label` is "Saved issue views" or "Saved pull request
views"; the tooltip is the selected view's name. The popup lists each view with
a `Check` icon when it is the selected, unmodified one and a `Bookmark`
otherwise, then a separator, then **"Save current view…"**, and for a selected
view **"Update saved view"** (only when modified), **"Rename view…"** and a
destructive **"Delete view"**.

Saving or renaming opens a dialog titled "Save issue view" / "Rename issue
view" (or the PR wording), description **"Save your search, filters, and sort
order on this device."**, one **"View name"** field (autofocused, capped at
`SAVED_VIEW_NAME_MAX_LENGTH`, the kind's own placeholder) with its validation
error in `text-sm --destructive-foreground` underneath, and Cancel / Save in the
footer; Save is disabled while the name is invalid. Views live in
`localStorage` per kind. A failed write keeps the dialog open and raises an
error toast titled "Could not save issue views" / "Could not save PR views"
with the description **"Local storage is unavailable or full. Try again after
freeing space or allowing storage."** Applying a view that was removed under
you raises **"This saved view was removed"** / **"Your name has been kept. Save
it as a new view or cancel."**

**Paged picker submenus** (labels, statuses, issue types, people) share
`PickerPageItems`: a **"Previous page"** item when past the first page and a
**"Next page"** item while more exist, both keeping the menu open, pages of
100. When the server truncated the list and has no next page, a disabled item
reads "More labels exist than are listed here." (or the people wording).

## Right panel wiring

A WORK page owns one right-panel ref (`ISSUES_PANEL_REF` for issues) in
`rightPanelStore`. Selecting a row opens a surface there and writes the
selection into the URL search; closing the panel clears those keys. The panel
itself is `RightPanelTabs` in `mode="inline"`, with the width remembered under
the page's own storage key (`t3code:issue-panel-width`) and a default of half
the window. Panel presence is animated by `usePanelPresence`, so the panel
stays mounted through its exit transition.

The pages register one document-level `keydown` handler that resolves
`rightPanel.toggle` and `rightPanel.close` out of the server's keybindings. It
does nothing while the command palette is open, while a type-to-focus floating
layer is up, when a context menu owns the shortcut, or when no surface is
selected; `rightPanel.close` first asks the tabs to close their selected tabs
and only then closes the page's own surface. Key repeats are swallowed.

## Checklist (applies to every WORK page)

1. The page fills the viewport and only the list column scrolls.
2. The header is exactly 52px tall, with the page title as the one breadcrumb
   item.
3. The right-panel toggle is the only panel control, and its tooltip names what
   must be selected first.
4. The content column is capped at 1152px with 16px between the toolbar and the
   list.
5. The toolbar wraps to a second line on a narrow window, with the search field
   taking the whole first line.
6. A loading list shows seven ghost rows, not a spinner.
7. A failed list with no rows shows the centred Empty with Retry; a failed
   refresh with rows shows the warning strip instead.
8. Rows are 56.5px tall with a two-line layout and the relative time
   right-aligned on the second line.
9. The selected row is painted `--accent` and does not drag the scroll position
   when the list updates.
