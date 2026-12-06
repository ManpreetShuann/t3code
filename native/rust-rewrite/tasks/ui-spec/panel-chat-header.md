# panel-chat-header — the thread breadcrumb strip

Read `_TOKENS.md` first for the scale, radii, font sizes and colour tokens.
The 52px `<header>` this lives inside belongs to `panel-chat-view.md`.

## Files read

- `apps/web/src/components/chat/ChatHeader.tsx` (417)
- `apps/web/src/components/WorkspaceBreadcrumb.tsx` (72) — the breadcrumb primitives
- `apps/web/src/components/ui/middle-truncate.tsx` — `MiddleTruncate`
- `apps/web/src/components/ProjectFavicon.tsx` — the project glyph
- `apps/web/src/components/chat/GuestShareControls.tsx:189-237` — `GuestShareIndicator`
- `apps/web/src/hooks/useThreadActionMenu.ts` (≈400) — the menu and every failure toast
- `apps/web/src/components/threadActionMenu.logic.ts` (377) — `buildThreadActionMenuItems`
- `apps/web/src/components/Sidebar.logic.ts` — `isTrailingDoubleClick`

## Route path

None. Rendered by `ChatView` inside `<header data-chat-header>`.

## Component tree, top to bottom (left to right)

```
div  ref=breadcrumbContainerRef
  flex min-w-0 flex-1 items-center gap-2 (8px) sm:gap-3 (12px)
  pr-10 (40px) when rightPanelOpen, else pr-24 (96px)   ← clears the panel controls
  onContextMenu=handleHeaderContextMenu
├ nav aria-label="Thread breadcrumb"  min-w-0 flex-1 overflow-clip
│      [overflow-clip-margin:2px]
│ └ ol  m-0 flex min-w-0 list-none items-center gap-2 (8px) sm:gap-3 (12px) p-0 text-sm (14px/20)
│   ├ [activeProject] li  flex min-w-0 items-center font-medium shrink-0 text-muted-foreground
│   │                      + "shrink"            ← this one item may shrink
│   │   └ button  aria-label="New thread in {project}"
│   │        inline-flex min-w-0 max-w-full cursor-pointer items-center gap-1.5 (6px)
│   │        rounded-sm (4px) text-muted-foreground transition-colors
│   │        hover:text-foreground
│   │        focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-inset
│   │          focus-visible:ring-ring
│   │        tooltip: "New thread in {project}"
│   │     ├ ProjectFavicon  size-3.5 (14px)
│   │     └ MiddleTruncate data-slot="workspace-breadcrumb-text"
│   │          value = project name, showTitle=false, variant="cap-aligned"
│   ├ [activeProject] li aria-hidden  flex shrink-0 items-center text-icon-muted
│   │   └ span "/"      (a WorkspaceBreadcrumbText)
│   ├ [parentThreadLink] li  flex min-w-0 items-center font-medium shrink-0 text-muted-foreground
│   │   └ button  aria-label="Open parent thread: {title}"
│   │        inline-flex min-w-0 max-w-full cursor-pointer items-center
│   │        rounded-sm text-muted-foreground transition-colors hover:text-foreground
│   │        focus-visible ring as above ; tooltip = the parent title
│   │     ├ span data-slot="workspace-breadcrumb-text" aria-hidden
│   │     │       (+ "w-0" when collapseParentTitle)       ← title squeezed to nothing
│   │     └ [collapseParentTitle] span aria-hidden data-parent-breadcrumb-ellipsis "..."
│   ├ [parentThreadLink] li aria-hidden "/"  text-icon-muted
│   └ li aria-current="page"  flex min-w-0 items-center font-medium text-foreground
│        min-w-10 (40px) flex-1
│     ├ one of three title forms (see States)
│     └ [not renaming && activeThreadLinkOrigin] Badge variant="info" size="sm"
│          text: "From {origin}"
│          tooltip: "Started by an agent on {origin} through a linked environment."
└ [isServerThread] GuestShareIndicator
     div flex shrink-0 items-center gap-1 (4px) text-muted-foreground text-xs (12px/16)
     ├ UserIcon size-3.5 (14px)
     ├ span — the share status (see States)
     └ Button size="xs" variant="ghost-muted"  "Stop sharing"  (disabled while closing)
```

`WorkspaceBreadcrumbText` is
`block min-w-0 truncate [text-box:trim-both_cap_alphabetic]` plus
`supports-[text-box:trim-both_cap_alphabetic]:py-1.5` (6px) — the padding only appears
in browsers that support cap trimming, so the 14px text sits on its cap height rather
than its line box. A port should centre the glyphs on cap height and give the row no
extra vertical padding.

`MiddleTruncate` with `variant="cap-aligned"` adds
`overflow-x-clip overflow-y-visible` and, on its inner span, `-mb-1 pb-1` (−4px/+4px)
so descenders are not clipped by the horizontal cut. The head span is measured and
clipped imperatively; the **tail** carries the `…` (`peer-data-overflow:before:content-['…']`)
so the ellipsis sits flush rather than leaving a ragged CSS gap. Truncation is in the
**middle** of the project name, not at the end.

### Parent-title collapse

An effect measures the `<ol>` after mount, on the next animation frame, on
`document.fonts` `loadingdone`, and on every resize. It sums each item's first child
width, adds the overflow of any unconstrained breadcrumb text, subtracts the ellipsis
width, adds `columnGap × (children − 1)`, and sets `collapseParentTitle` when that total
exceeds `list.clientWidth`. Collapsed, the parent title's span becomes `w-0` and a
literal `...` (three ASCII periods, **not** U+2026) shows in its place; the tooltip and
`aria-label` still carry the full title. The measurement re-runs when the project name,
thread title, parent link, interface font or rename state changes.

## Visible strings (verbatim)

| string | where |
| --- | --- |
| `Thread breadcrumb` | `nav` aria-label |
| `No project` | project name when the project is a scratch project |
| `New thread in {project}` | project button aria-label **and** its tooltip |
| `Open parent thread: {title}` | parent button aria-label |
| `...` | the collapsed parent title (three periods) |
| `/` | both separators |
| `Thread actions for {title}` | title button aria-label |
| `Thread title` | the rename input's aria-label |
| `From {origin}` | the link-origin badge |
| `Started by an agent on {origin} through a linked environment.` | that badge's tooltip |
| `Guest link expired` | guest indicator, past `expiresAt` |
| `{guestName} is a guest` | guest indicator, named guest |
| `Guest link active` | guest indicator, unnamed guest |
| `Stop sharing` | guest indicator button |
| `Project settings` | the one-item context menu on a local (non-server) thread |

Toasts raised from here:

| type | title | description |
| --- | --- | --- |
| warning | `Thread title cannot be empty` | — |
| error | `Failed to rename thread` | the error's message, or `An error occurred.` |
| error | `Thread actions unavailable` | `This thread has not loaded yet.` |
| error | `Thread action unavailable` | `This connection cannot change threads.` |

## The thread action menu

Opened from the title button (`openMenuFromTitle`, anchored at the button's
`left`, `bottom + 4`) or by right-clicking anywhere in the header. It is a **native**
context menu via `localApi.contextMenu.show`, so a port must build a platform menu, not
a popover. `buildThreadActionMenuItems` yields, in order, with each group present only
when its condition holds:

| id | label | icon | condition / state |
| --- | --- | --- | --- |
| `find` | `Find in thread` | text-search | `onFindInThread` provided |
| `new-thread-on-branch` | `New thread on {branch}` | message-square-plus | thread has a branch |
| `pin` / `unpin` | `Pin thread` / `Unpin thread` | pin / pin-off | pinning supported |
| `settle` / `unsettle` | `Settle thread` / `Un-settle thread` | circle-check | settlement supported |
| `snooze` / `unsnooze` | `Snooze` / `Wake thread` | clock | snooze supported; `Snooze` opens a submenu of presets then `Custom…` |
| `rename` | `Rename thread` | pencil | always (disabled without an inline editor) |
| `regenerate-title` | `Regenerate title`, or `Regenerating…` while one runs | refresh-cw | title regeneration supported |
| `mark-unread` | `Mark unread` | mail-open | the latest run can be marked unread |
| `share-guest` | `Share with guest` | user-plus | guest sharing available |
| `move-workspace` | `Move to project…` | folder | not a subagent, handoff possible, workspace moves allowed |
| `continue-elsewhere` | `Continue on another machine…` | monitor-up | handoff possible and thread moves allowed |
| `filter-by-project` | `Filter by {project}` / `Show all projects` | folder-tree | a project filter is in play (sidebar only) |
| `turn-into-project` | `Turn into project` | folder-plus | eligible; **disabled while running** |
| `auto-settle` | `Auto-settle behavior` | timer | opt-out supported; children `Follow settings` / `Never` |
| `copy` | `Copy` | copy | always; children `Path` (folder), `Branch` (git-branch, only with a branch), `Thread` (message-square), `Thread ID` (hash) |
| `project-settings` | `Project settings` | settings | always |
| `archive` | `Archive thread` | archive | **separator above**; disabled while running |
| `delete` | `Delete` | trash | destructive |

Without the operate scope every item that writes is disabled, children included, except
triage actions when triage is separately permitted.

Menu action failures all surface as stacked error toasts whose description is the
error's message or `An error occurred.`:

`Failed to snooze thread`, `Could not create thread`, `Failed to settle thread`,
`Failed to un-settle thread`, `Failed to wake thread`, `Failed to pin thread`,
`Failed to unpin thread`, `Failed to update auto-settle`, `Could not turn thread into a
project`, `Failed to copy path`, `Failed to copy branch`, `Failed to copy thread ID`,
`Failed to archive thread`, `Thread archived, but navigation failed`,
`Failed to delete thread`. `Path unavailable` / `This thread does not have a workspace
path to copy.` when neither a worktree path nor a project cwd exists. Success toast
`Project created` with the thread title as description. Branch-copy clipboard failures
use `Clipboard API is unavailable while copying branch name.` and `Failed to copy branch
name to the clipboard.`

Confirmations (native dialogs, only when the matching setting is on):

- archive → `Archive thread "{title}"?`
- delete → `Delete thread "{title}"?` then, on a second line,
  `This permanently clears conversation history for this thread.`, variant destructive

## States

**Title, server thread, not renaming.** A button
`group/thread-title inline-flex min-w-0 max-w-full cursor-pointer items-center gap-1
rounded-sm text-left`, `aria-haspopup="menu"`, with the focus-visible inset ring. Inside:
`<h2 class="min-w-0" dir=auto-resolved>` wrapping the breadcrumb text, then a
`ChevronDownIcon size-3.5` (14px) in `text-muted-foreground` at `opacity-0`, going to
`opacity-100` on `group-hover` **or** `group-focus-visible`, with `transition-opacity`.
Tooltip = the full title.

**Title, local (draft) thread.** No button and no chevron — an `<h2 aria-label={title}
class="min-w-0 flex-1">` with the same tooltip. Right-clicking the header then shows a
one-item native menu, `Project settings`, and only when `onOpenProjectSettings` was
passed.

**Title, renaming.** An `<input autofocus dir="auto" aria-label="Thread title">`,
`min-w-0 flex-1 rounded-sm bg-transparent text-sm font-medium text-foreground
outline-none ring-1 ring-inset ring-ring/50 focus:ring-ring`. It selects all on focus.
The link-origin badge is hidden while renaming.

Rename resolution (`resolveRenameCommit`): trim; empty → `reject-empty` (warning toast,
no write); unchanged from the original → `noop`; otherwise commit the trimmed title.

**Rename entry** requires a server thread **and** the operate scope. Double-clicking the
title starts it, but only without Meta/Ctrl/Shift/Alt, only when the click did not land
on `[data-thread-title-chevron]`, and only through the in-page menu (a native menu
swallows the second click). `isTrailingDoubleClick(event.detail)` suppresses the menu
open on the second click of a double-click.

**Rename exit.** `Enter` commits. `Escape` is prevented, cancels synchronously
(`flushSync`) and returns focus to the title button with `preventScroll`. Blur commits,
unless the rename was already committed, or focus moved into a `<button>` — in which
case it cancels, so clicking a toolbar button does not silently rename. IME composition
(`isComposing` or keyCode 229) is ignored.

**Rename invalidation.** If the active thread id or environment id changes, or the
operate scope is lost, the rename state is dropped during render.

**Guest share.** Hidden entirely when there is no share. Past `expiresAt` the status
reads `Guest link expired` (the share stays on the thread until the owner clears it).
The `Stop sharing` button is `disabled` while the close command is in flight.

**Right panel open.** Container padding drops from `pr-24` (96px) to `pr-10` (40px),
because the panel's own title bar then holds the controls.

## Interactions and keyboard

| input | effect |
| --- | --- |
| click project crumb | new thread in that project |
| click parent crumb | open the parent thread |
| click title (server thread) | native thread action menu at the title's bottom-left + 4px |
| double-click title | start rename (operate scope only) |
| right-click header | thread action menu at the pointer; on a local thread, a `Project settings` menu |
| `Enter` in rename | commit |
| `Escape` in rename | cancel and refocus the title |
| blur rename | commit, unless focus went to a button |
| `Tab` | project crumb → parent crumb → title button → `Stop sharing` |

No keybinding is registered here. `Find in thread` is reachable from the menu; its
shortcut lives in the FIND family (see `_TOKENS.md`).

## Data

| RPC tag | used for | fields read |
| --- | --- | --- |
| `dispatchCommand` → `thread.updateMetadata` | rename | input `{ threadId, title }` |
| `dispatchCommand` → `thread.regenerateTitle` | `Regenerate title` | `{ threadId }` |
| `dispatchCommand` → `thread.closeGuestShare` | `Stop sharing` | `{ threadId }` |
| `subscribeShell` (thread shell) | the menu's whole state | `branch`, `pinnedAt`, `settledOverride`, `autoSettleDisabledAt`, `titleRegeneration`, `runtime`, `latestRun`, `lineage.relationshipToParent`, `handoff`, `worktreePath`, `projectId`, `environmentId`, `title`, `id` |
| `subscribeShell` (link origin) | the `From {origin}` badge | `linkOrigin.label` |
| guest share atom | the indicator | `expiresAt`, `guestName`, `messages[].status` |

Props from `ChatView`: `activeThreadEnvironmentId`, `activeThreadId`,
`activeThreadTitle`, `activeThreadLinkOrigin`, `isServerThread`, `activeProject`
(`title`, `isScratch`, `workspaceRoot`), `parentThreadLink` (`threadId`, `title`),
`rightPanelOpen`. Settings read: `fontFamilySans`, `confirmThreadDelete`,
`confirmThreadArchive`, `timestampFormat`, the project-grouping settings.

Scopes: every write is gated on `AuthOrchestrationOperateScope` for the thread's
environment, checked again at commit time (not only at render).

## Checklist for a screenshot reviewer

1. Row is vertically centred in the 52px header; the 14px text sits on cap height with
   no visible extra padding.
2. Crumb gap is 8px under 640px and 12px at or above it; the separators are `/` in
   `text-icon-muted`.
3. Project name truncates in the **middle** with a flush `…`, not at the end.
4. Project crumb is `text-muted-foreground` and turns `text-foreground` on hover; the
   favicon is 14px with a 6px gap to the name.
5. Current title is `text-foreground font-medium`; the crumbs before it are muted.
6. Chevron beside the title is invisible until hover or keyboard focus, then 14px muted.
7. With a parent thread, squeezing the window collapses the **parent** title to `...`
   while the current title keeps its space.
8. Right padding is 96px with the right panel closed and 40px with it open — the title
   must not slide under the panel controls.
9. Double-clicking the title turns it into an inline input with all text selected and a
   1px `ring-ring/50` inset ring that goes full `ring-ring` on focus.
10. `Escape` while renaming restores the old title and puts focus back on the title
    button without scrolling the view.
11. A link-origin thread shows a small `info` badge reading `From {origin}` right of the
    title, and it disappears while renaming.
12. A shared thread shows a 14px user icon, the share status in 12px muted text, and an
    `xs` ghost-muted `Stop sharing` button, all right-aligned.
13. A draft thread's title is plain text with no chevron and no menu on click.
