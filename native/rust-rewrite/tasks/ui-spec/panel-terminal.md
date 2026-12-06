# panel-terminal — the terminal surface and the thread terminal drawer

One component serves two presentations: `mode="panel"` is the right-panel
surface of kind `terminal` (`panel-right-tabs.md`), and `mode="drawer"` is the
bottom drawer of a thread's chat column. Tokens and primitives are in
`TOKENS-B.md`.

## Original files read

| File | Lines | What it gives |
| --- | --- | --- |
| `apps/web/src/components/ThreadTerminalDrawer.tsx` | 2094 | the whole surface: frame, resize, split panes, the sidebar, the viewport, the context menu, the input path |
| `apps/web/src/components/PersistentThreadTerminals.tsx` | 377 | the mount that keeps sessions alive across route changes |
| `apps/web/src/lib/terminalCloseConfirm.ts` | 55 | the close confirmation |
| `apps/web/src/components/terminal/closingTerminals.ts`, `terminalInputWriter.ts`, `useThreadTerminalActions.ts` | — | close bookkeeping, the write path, the new/split/close actions |
| `apps/web/src/types.ts` | — | `MAX_TERMINALS_PER_GROUP = 4` |

The grid itself is drawn by a WASM surface (libghostty-vt) mounted into a bare
`div`; it is not an HTML tree. See **Gaps**.

## Frame

An `aside` carrying `data-thread-terminal-drawer` and
`data-terminal-owner="right-panel"` or `"drawer"`,
`relative flex min-w-0 flex-col overflow-hidden bg-background`.

- **panel**: `h-full flex-1`, no border, no resize handle.
- **drawer**: `z-45 shrink-0 border-t border-border/80`, with an explicit
  height.

In drawer mode, and only while visible, the `aside` is a workspace focus area
(`terminal`, order 5, label **"Terminal"**).

### Drawer height

| Value | Number |
| --- | --- |
| minimum | 180px |
| window cap | `max(180, floor(viewportHeight × 0.75))` |
| column cap | `max(0, chatColumnHeight − headerHeight − composerHeight)` |
| effective max | `min(window cap, column cap)` when the column is measured, else the window cap |

The column cap exists because the composer overlays the timeline, so flex
layout cannot reserve its height; without it a tall drawer pushes the composer
into the header. The stored height is clamped into this range (and rounded);
a non-finite stored height falls back to the default thread terminal height.

**Resize handle** (drawer only): `absolute inset-x-0 top-0 z-20 h-1.5
cursor-row-resize touch-none`, `h-4` on a coarse pointer. A drag captures the
pointer and writes only the custom property
`--terminal-drawer-drag-height` on the `aside`, which outranks the rendered
height while it is set; the store hears the height **once**, at pointer-up. A
drag that ends where it started writes nothing, so a stored preference taller
than the current cap survives.

The layout is measured before the first visible paint (the window and the
column may have resized while the drawer was hidden and not listening), then on
window resize and on resizes of the chat column and its header. A column resize
that changed only the width — every frame of a right-panel drag — is ignored,
because the surface refits itself for those. A live drag is re-clamped when the
budget shrinks under it.

## Groups and terminals

Terminal ids are normalized first: trimmed, empties dropped, duplicates
dropped. Groups are then rebuilt from the stored groups, keeping only ids that
are still valid and not already assigned, dropping empty groups, giving each
group a unique id (suffixed `-2`, `-3`, … on a collision), and finally putting
any unassigned terminal in a group of its own. A group's split direction is
`vertical` or, by default, `horizontal`.

At most **4** terminals per group. Reaching that disables both split buttons,
which then read **Split Terminal Horizontally (max 4 per group)** and **Split
Terminal Vertically (max 4 per group)**.

`hasTerminalSidebar` is true once there is more than one terminal in the whole
drawer. Group headers show when there is more than one group, or any group
holds more than one terminal.

## Action buttons

`TerminalActionButton` is a bare `button` wrapped in a hover-opening `Popover`
whose popup is tooltip-styled, `side="bottom" sideOffset={6} align="center"`,
`pointer-events-none select-none`. The label is both `aria-label` and the
popup's text. Disabled it gets `opacity-64 cursor-not-allowed`,
`aria-disabled`, and no click handler.

Labels, each with its resolved shortcut appended in parentheses when one is
bound:

| Action | Label | Icon (13px, `size-3.25`) |
| --- | --- | --- |
| split horizontally | **"Split Terminal Horizontally"** | `SquareSplitHorizontal` |
| split vertically | **"Split Terminal Vertically"** | `SquareSplitVertical` |
| new | **"New Terminal"** | `Plus` |
| close | **"Close Terminal"** | `Trash2` |

Every one of them is disabled without the terminal-operate grant.

### Floating cluster (no sidebar, i.e. exactly one terminal)

A `pointer-events-none absolute right-2 top-2 z-20` wrapper holding a
`pointer-events-auto inline-flex items-center overflow-hidden rounded-md border
border-border/80 bg-background shadow-xs` strip: the four buttons at `p-1` in
`text-foreground/90`, each separated by a `h-4 w-px bg-border/80` rule. Hover
is `bg-accent`; a split button at the limit keeps a transparent hover.

### Sidebar header (two or more terminals)

The sidebar is an `aside`, `w-36 min-w-36`, `border border-border/70`,
`bg-muted/10`. Its header is a **22px** row, `border-b border-border/70`, with
the four buttons right-aligned and full height at `px-1`, separated by
`border-l border-border/70` rather than rules, hover `bg-accent/70`. On a
coarse pointer the button row is raised to `z-30` so it keeps its taps above
the taller touch resize handle.

## Split panes

A CSS grid filling the group: `grid-template-rows: repeat(n, minmax(0, 1fr))`
when the group is split vertically, else `grid-template-columns: repeat(n,
minmax(0, 1fr))`.

Each pane is `min-h-0 min-w-0` with a divider border — `border-t` (vertical
split) or `border-l` (horizontal), suppressed on the first pane — coloured
`--border` for the active terminal and `--border/70` for the rest. A
pointer-down anywhere in a pane makes that terminal active (captured, so it
beats the surface's own handling).

The pane holds the viewport: a bare `div`, `relative h-full w-full
overflow-hidden bg-(--terminal-background)`, `tabIndex -1`. The WASM surface is
mounted into it.

The outer row is `flex h-full min-h-0 bg-(--terminal-background)`, with
`gap-1.5` when the sidebar is present.

## Sidebar list

Scrollable, `min-h-0 flex-1 overflow-y-auto px-1 py-1`; each group is a
`pb-0.5` block.

**Group header** (when shown): a 22px full-width button, `rounded px-1.5
gap-1 text-2xs`, holding a 12px icon, the group label truncated, and the
terminal count in `text-muted-foreground/70 text-3xs tabular-nums`. Active
group: `bg-accent/50 text-foreground`; otherwise `text-muted-foreground` with
hover `bg-accent/40 text-foreground`. Clicking it activates the group's active
terminal (its own if the group holds the active one, else its first).

| Group shape | Label | Icon |
| --- | --- | --- |
| one terminal | **"Single"** | `Square` |
| split vertically | **"Stacked"** | `SquareSplitVertical` |
| split horizontally | **"Side by side"** | `SquareSplitHorizontal` |

**Terminal row**: `group/tab flex h-6 w-full items-center gap-0.5 rounded-md
pl-1.5 text-xs`. Active: `bg-accent text-foreground`; otherwise
`text-muted-foreground` with hover `bg-accent/60 text-foreground`. It holds the
same `PanelTabCloseButton` as a panel tab (see `panel-right-tabs.md`): a 12px
`TerminalSquare` that becomes an X on row hover, with `aria-label` and tooltip
**Close `<terminal>`**, or **Close `<terminal>` (`<shortcut>`)** for the active
one. Without the operate grant the icon is plain, with no close button. Then
the label, truncated, in a button filling the rest of the row (`pr-2`).

## Empty state

With no terminals at all, the frame holds a centred column, `gap-3 px-4 py-6
text-center text-sm text-muted-foreground`: **"No terminal sessions for this
thread yet."** and an `xs outline` button with the **New Terminal** label,
disabled without the operate grant.

## Close confirmation

Closing a terminal — from the cluster, the sidebar row, or the shortcut — goes
through a native confirm dialog, `variant: "destructive"`. Without the local
API (i.e. in the browser) it closes straight away. The client setting
`confirmTerminalClose` can switch it off; if the settings cannot be read, the
confirmation is kept.

One terminal:

> Close terminal "`<label>`"?
> This stops the running process and clears its history.

More than one:

> Close `<n>` terminal(s)?
> This stops their running processes and clears their histories: "`<a>`", "`<b>`".

The grant is re-read after the dialog resolves, so a grant lost while the
dialog was open cancels the close.

## Terminal context menu

Native, built from the selection state:

| Item | Disabled when |
| --- | --- |
| **Add to chat** | no selection (omitted entirely when the caller forbids it) |
| **Copy** | no selection |
| **Paste** | the session is read-only |
| **Select all** | — |
| **Jump to latest** | — |

Failures are reported in the terminal's own error channel:
**"Unable to copy terminal selection"**, **"Failed to copy terminal selection
to the clipboard."**, **"Unable to read the clipboard"**, **"Failed to read
terminal input from the clipboard."**, **"Unable to open the terminal context
menu"**.

## Session, input and output

- The surface reads the session atom itself, so output chunks never re-render
  React. The viewport only mounts the atom.
- A resize sends `{ threadId, terminalId, cols, rows }`. On failure it asks the
  surface to **resend its current grid** rather than retrying the old one — a
  newer resize may already be queued behind it — and retries at most once per
  output generation.
- On exit the surface is given a system line, **"Terminal closed"** when the
  session is closed or **"Process exited"** otherwise, and the session-exited
  callback runs on the next tick. A new generation at `running` clears the
  handled-exit flag, so a reconnect prints the line again later.
- Write failures report **"Terminal write failed"**. Other reported failures:
  **"Failed to move cursor"**, **"Failed to delete terminal input"**,
  **"Failed to clear terminal"**, **"Failed to close interrupted paste"**,
  **"Terminal paste interrupted. Paste again when the terminal is ready."**,
  **"Unable to initialize libghostty-vt"**.
- Links: **"Opening links is unavailable in this browser."**, **"Unable to open
  link"** (as a report and, for the system browser path, as an error toast with
  the thrown message or **"An error occurred."**), **"Unable to open path"**.
- The input element's `readOnly` tracks the operate grant, set in a layout
  effect so it is right before paint.
- Focus: each viewport registers itself as a focus target for its
  `(threadRef, terminalId)`. It auto-focuses **once** per viewport — a
  re-attached ref must not pull focus back on every render of a chatty terminal
  — and a focus request waits for the operate grant or for the viewport to
  become visible. On teardown, focus is returned to the mount if it held focus
  and write access is still there.
- The viewport is keyed by `[environmentId, threadId, terminalId, cwd,
  worktreePath, runtimeEnv signature]`, so any change of launch location is a
  new session rather than a mutated one.
- Advanced typography is a `localStorage` preference read from the typography
  settings key and passed through to the surface.

## Gaps

Not laid out, because it is not an HTML tree: the terminal grid itself
(libghostty-vt WASM surface) — its cell metrics, cursor, selection highlight,
scrollback and link underlining. A porting worker will put a GPUI terminal
widget in the viewport `div`'s place; everything around it is specified here.
The same goes for `PersistentThreadTerminals`, which is a mount strategy rather
than a visual: it keeps sessions alive across route changes and has no chrome
of its own.

## Screenshot-review checklist

1. Panel mode: the surface fills the panel body under the tab bar, with no top
   border and no resize handle.
2. Drawer mode: a `--border/80` top border, height between 180px and 75% of the
   viewport, and never tall enough to push the composer into the header.
3. Dragging the drawer's top edge resizes live and stores the height only on
   release.
4. One terminal: the floating four-button strip at the top right, rounded,
   bordered `--border/80`, with hairline separators and `shadow-xs`.
5. Two or more: a 144px sidebar on the right with a 22px header holding the same
   four buttons, separated by borders rather than rules.
6. Split panes divide the group evenly; the active pane's divider is `--border`
   and the others `--border/70`.
7. At four terminals in a group both split buttons are at 64% opacity with the
   "(max 4 per group)" tooltip.
8. Sidebar group headers read Single / Stacked / Side by side with the matching
   icon and the count on the right.
9. Hovering a sidebar row turns its terminal icon into an X.
10. Without the operate grant every action button and every row close button is
    gone or disabled, and the input accepts nothing.
11. The empty state centres the sentence and one outline "New Terminal" button.
12. Closing shows the destructive native dialog with the terminal's label in
    quotes.
13. The terminal background is `--terminal-background`, not `--background`,
    including the gap between panes.
14. After a process exits, the grid shows "Process exited" (or "Terminal
    closed") as a system line before the pane goes away.
