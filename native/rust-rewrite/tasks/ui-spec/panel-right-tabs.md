# panel-right-tabs — the workspace right panel and its tab strip

This is the container every other panel spec sits inside: `panel-diff.md`,
`panel-files.md`, `panel-terminal.md`, `panel-preview.md`,
`panel-pull-request-detail.md`, `panel-issue-detail.md`. Colour tokens and
control primitives are in `TOKENS-B.md`; the pages that mount it are
`issues.md`, `pull-requests.md`, `workflows.md` (via `work.md`) and the thread
route (the other spec worker's lane).

## Original files read

| File | Lines | What it gives |
| --- | --- | --- |
| `apps/web/src/components/RightPanelTabs.tsx` | 1896 | the tab strip, the launcher, the context menu, the surface titles and icons |
| `apps/web/src/components/preview/PreviewPanelShell.tsx` | 246 | the frame: modes, width, collapse, focus return |
| `apps/web/src/components/preview/RightPanelResizeHandle.tsx` | 36 | the drag handle |
| `apps/web/src/hooks/usePreviewPanelInlineSize.ts` | ~75 | width bounds and storage |
| `apps/web/src/components/ui/panel-tab-close-button.tsx` | 34 | the icon-to-X close affordance |

## Frame (`PreviewPanelShell`)

Four modes: `inline`, `sheet`, `sidebar`, `embedded`. Only `inline` is
resizable and collapsible.

Host element: `relative flex h-full min-h-0 min-w-0 max-w-full flex-col
self-stretch bg-background`.

- `inline`, not maximized: `shrink-0 border-l border-border`, width set from
  the resizable width custom property.
- `inline`, maximized: `flex-1`, `width: 100%`, **no** left border — the
  maximized panel meets the sidebar border or the window edge, so a second
  border would double up.
- every other mode: `w-full`, no border, no handle.

Data attributes a port should mirror for test hooks:
`data-preview-panel-mode`, `data-preview-panel-maximized`,
`data-right-panel-tabbar`, `data-right-panel-tab-list`,
`data-right-panel-surface-content`.

### Width

| Value | Number |
| --- | --- |
| default width | 540px, or the caller's `defaultWidth` (the pull requests page passes `floor(window.innerWidth / 2)`) |
| minimum | 360px |
| maximum | `max(360, min(floor(viewportWidth × 0.7), floor(rowWidth) − 360))` |
| storage key | `t3code:preview-panel-width` by default; callers override (`t3code:pull-request-panel-width`, `t3code:issue-panel-width`, `t3code:workflows-panel-width`) |

The 360px subtrahend is the sibling chat column's own minimum: below it the
composer overflows. The cap is recomputed on window resize (coalesced to one
`requestAnimationFrame`) and on any resize of the row the panel shares, and it
is measured in the ref callback, before paint, so a restored width that is now
too wide never flashes. The cap is never allowed below the minimum: an inverted
clamp would overwrite the saved width when a drag ends.

### Resize handle

`role="separator"`, `aria-orientation="vertical"`, absolutely positioned on the
panel's **left** edge, full height, `w-1` (`w-2` on a coarse pointer),
`cursor-col-resize`, `touch-none select-none`, `z-40`. Inside it a 1px hairline
translated left by half its width: transparent at rest, `--border` on hover,
`--primary/60` on focus-visible and while active, 150 ms colour transition.
Present only in `inline` mode and only while not maximized.

### Collapse

A panel is collapsible when it is `inline` **and** the caller passes `open`.
Collapsed means `width: 0px` and `pointer-events-none`, and the host gets the
`inert` attribute.

Width animates **only** for an open or a close: the duration comes from
`--panel-animation-duration` under `[data-panel-animations=true]`, with
`ease-out`, and an opening panel starts at `w-0`. Any other width change (a
drag, a window resize) sets `transition-duration: 0ms` in the same commit as
the width, so the browser never starts an animation; the next open or close
re-enables it in its own commit.

Content is pinned to the right edge while collapsing (`flex justify-end` inside
an `overflow-clip` box, the inner column at `calc(width - 1px)`), so closing
uncovers the chat instead of sliding the tab bar under the title-bar controls.

### Focus

- Entering the panel records where focus came from (React focus events, so
  content that focuses itself while mounting — a terminal does — is seen).
- Before a collapse paints, focus is moved out and only then is the host made
  inert.
- Focus returns to the element it came from when that element is still
  connected, outside the panel and focusable; otherwise to
  `[data-right-panel-toggle]`.
- On unmount the return is queued in a microtask, because the unmount moves the
  toggle, and is applied only if removal dropped focus on `body` (or on a
  toggle that was pressed).
- A pointer press on the toggle is told apart from keyboard focus by
  `[data-right-panel-toggle]:active`.

The host is a workspace focus area (`panel`, order 4) with label **Workspace
panel: `<surface title>`**, or **"Workspace panel"** when nothing is focused,
and a focus key of `panel:<environmentId>:<activeSurfaceId or "empty">`.

## Tab bar

Height and min-height `--workspace-topbar-height` (52px), `shrink-0`,
`flex items-center gap-1`, `pl-2`. Right padding is **112px** (`pr-28`) in
`inline` mode with no layout controls — the space the window controls need —
and **12px** otherwise. On desktop, when the panel owns the title bar, the bar
is a drag region, gains the window-controls-overlay inset, and a maximized
inline panel also takes the collapsed-sidebar title-bar inset.

Layout: a `flex h-full min-w-0 flex-1 items-center gap-1` strip holding a
horizontal `ScrollArea` (`radius="none"`, scrollbars hidden, scroll fade), then
the overflow scroll buttons, then the caller's layout controls.

Inside the scroll area: `flex h-full w-max min-w-full items-center gap-1`, the
sortable tab list, then the add-surface button.

**Wheel.** A vertical wheel over the strip scrolls it horizontally
(`DOM_DELTA_LINE` × 16, `DOM_DELTA_PAGE` × viewport width) and the event is
consumed only when the scroll actually moved, which keeps Chromium from
starting the swipe-navigation gesture. Horizontal input is left to the browser.

**Overflow buttons.** Shown only while the strip overflows (1px tolerance):
a `role="group"` with `aria-label` **"Scroll panel tabs"** holding two
`icon-xs ghost` buttons, `aria-label` and tooltip **"Scroll tabs left"** and
**"Scroll tabs right"**, each disabled at its end of the range.

A newly activated tab, or tabs that have just begun to overflow, are scrolled
into view with `block: "nearest", inline: "nearest"`.

## A tab

`h-6 max-w-36 shrink-0`, `rounded-md`, `pl-1.5 pr-2`, `text-xs`,
`flex items-center gap-0.5`, `relative isolate`, `cursor-pointer`.

| State | Styling |
| --- | --- |
| active | `bg-accent text-foreground` |
| idle | `text-muted-foreground`, hover `bg-accent/60 text-foreground` |
| selected (multi-select) | `bg-primary/15 text-foreground ring-1 ring-inset ring-primary/50`, hover `bg-primary/20` |
| dragging | raised to `z-10` |

Contents, left to right:

1. **Icon / close button** (`PanelTabCloseButton`): a 16px button,
   `rounded-sm`, hover `bg-muted`, `aria-label` **Close `<title>`**. It shows
   the 12px surface icon at rest and swaps it for a 12px `X` while the **tab**
   is hovered or the close button itself is focus-visible. So the tab has no
   separate close affordance: the icon *is* the close button. A pending surface
   adds a 6px filled dot at the icon's bottom-right (`-right-0.5 -bottom-0.5
   rounded-full bg-current`).
2. **Audio button**, only for a preview surface that is audible and has a
   resolvable runtime tab: 16px, `rounded-sm`, hover `bg-muted`, 12px
   `Volume2Icon` or `VolumeOffIcon`, `aria-label` and tooltip **Mute
   `<title>`** / **Unmute `<title>`** (the tooltip reads **"Mute tab"** /
   **"Unmute tab"**).
3. **Title**, truncated, inside a button whose `::before` covers the whole tab
   at `-z-10` so the hit area is the tab. `aria-pressed` is true while the tab
   is active or selected. A side-chat tab with a state adds `aria-label`
   **`<title>`, `<state>`** where state is **"needs approval"**, **"needs
   input"** or **"running"**.

Tooltip: the title, or for a device surface a two-line block with the title and
then, in `--muted-foreground`, `<host label> · <version>` — falling back to
**"Device host"** and to `iOS` / `Android`.

**Rename** (device surfaces only, when the caller allows it): double-click
without Shift turns the title into an inline `input`, `w-24`, `rounded-sm
bg-background px-1`, `ring-1 ring-inset ring-ring`, autofocused and
select-all. Enter commits (via blur), Escape restores the old value and blurs,
blur commits. Key events are stopped so the strip's own handlers do not see
them; IME composition is ignored.

### Interactions

| Input | Effect |
| --- | --- |
| click | activates the surface and clears the selection |
| Shift-click | extends the selection from the focused tab to this one; Shift-clicking the focused tab clears it |
| middle click | closes the tab; `mousedown`/`mouseup` for button 1 are also defaultPrevented, because Chromium on Linux only suppresses primary-selection paste when `mouseup` is cancelled |
| click the icon | closes the tab |
| drag | reorders; restricted to the horizontal axis and to the first scrollable ancestor; a multi-selected drag moves the whole selection, sharing one transform through `--selected-tab-drag-transform` set on the strip before paint (including during autoscroll) |
| Escape in the strip | clears the selection |
| right click | the context menu below |

Dragging is disabled when the caller passes no move handler, and on the tab
being renamed.

### Tab context menu

Built as a native menu through the local API, so it is desktop-only. Items, in
order, with everything conditional omitted:

| Item | Shown when | Disabled when |
| --- | --- | --- |
| **Open in main view** | surface is a thread or linked thread, and the caller handles it | — |
| **Rename** | device surface, rename allowed | — |
| **Copy path** | file surface that is not an attachment | — |
| **Duplicate** | preview surface | browser unavailable, no preview tab, or no duplicate handler |
| **Mute tab** / **Unmute tab** | preview surface | no desktop overlay yet, or the runtime tab id cannot be resolved |
| **Close selected tabs** | this tab is in the selection | — |
| **Close** | this tab is not in the selection | — |
| **Close others** | always | only one surface |
| **Close to the right** | always | this is the last surface |
| **Close all** | always | no surfaces |

The mute item stays disabled until the desktop overlay state arrives: a server
session id can resolve while the preview manager's `createTab` is still in
flight, and muting then fails with an error nothing surfaces to the user.

## Surface titles

| Surface kind | Title |
| --- | --- |
| `diff` | **"Diff"** |
| `files` | **"Files"** |
| `file` | the base name (after the last `/` or `\`) |
| `terminal` | the terminal's label, else the generated label for its id |
| `pull-request` | `#<number>` |
| `pull-requests` | **"Linked items"** |
| `issue` | `#<key>` when the key is all digits (a git host numbers its issues), else the key itself (a tracker like Linear names them) |
| `device` | the surface title, else the target's name, else **"Device"** |
| `thread` | the thread's own title once loaded (a subagent's is formatted), else **"Thread"** |
| `workflow-run` | the surface's title |
| `linked-thread` | the linked-thread title, else **Thread on `<label>`** |
| `preview` | the page title; else the URL's host; else **"Browser"** (also while idle or unparseable) |

## Surface icons (12px)

| Kind | Icon |
| --- | --- |
| `preview` | the captured favicon, then the public favicon provider at 32px, then `Globe2`. A captured favicon is used only when its page URL is same-origin with the current URL. |
| `diff` | `FileDiff` |
| `files` | `Files` |
| `file` | the file-type icon for the path, themed light or dark |
| `terminal` | `TerminalSquare` |
| `pull-request` | the pull request's state glyph, seeded from the list so it is right before the detail loads |
| `pull-requests` | `PullRequestGlyph.link` |
| `issue` | the issue's state glyph |
| `thread` | a side-chat dot: amber-ish for **needs approval**, for **needs input**, a running mark while the runtime is active, nothing otherwise. The dots are static, because a side chat can stay open for a whole run. |
| `linked-thread` | `MessagesSquare` |
| `workflow-run` | the workflow icon |
| `device` | `AppleIcon` for iOS, `AndroidIcon` for Android, else `Smartphone` |

## Add-surface button and menu

A `shrink-0 icon-xs ghost-muted` button with a 14px `Plus`, `aria-label`
**"Add panel surface"**, shown only when the panel is open and the caller
offers at least one surface. Its menu is aligned `start`, side `bottom`, offset
6.

Eight actions, each with an icon, a one-letter shortcut, and a disabled reason:

| Label | Icon | Key | Unavailable hint |
| --- | --- | --- | --- |
| **Browser** | `Globe2` | **B** | "Only available in the desktop app." |
| **Terminal** | `TerminalSquare` | **T** | "Available when a project is open." |
| **Files** | `Files` | **F** | "Available when a project is open." |
| **Diff** | `FileDiff` | **D** | "Available for Git repositories." |
| **Pull request** | `PullRequestGlyph.pullRequest` | **P** | "No pull request on this branch yet." |
| **Linked items** | `PullRequestGlyph.link` | **L** | "No linked items available." |
| **Device** | `Smartphone` | **M** | "Available from a thread." |
| **Side chat** | `MessagesSquare` | **S** | "Available after the first message." |

Side chat appears only when the caller passes its handler, and the caller may
override its disabled reason.

When more than one browser profile exists, **Browser** becomes a submenu whose
items are the profile names (popup `max-w-56`); a click on the submenu trigger
itself opens the default profile, except from a touch pointer, where it only
opens the submenu.

Each letter also works as a bare keypress while the menu is open. The handler
is on a capture-phase window listener, and is skipped while any floating layer
is open or playing its exit transition — dialog, alert dialog, command dialog,
menu, select, popover, combobox, autocomplete popups, or a native context menu
— and while the event target is a typing context.

## Empty state (`RightPanelEmptyState`)

Shown in place of the children whenever no surface is active. The whole area is
a workspace focus default, `tabIndex 0`, `aria-label` **"Open a surface"**,
`flex min-h-0 flex-1 items-center justify-center overflow-y-auto px-6` with
bottom padding of one topbar height so the list is optically centred; it
carries `data-surface-launcher-keys` listing the available shortcut letters.

Inside, a `w-full max-w-xs py-6` column: an `h3` **"Open a surface"**
(`mb-3 text-center font-medium text-sm`), then the eight rows at `gap-0.5`.

- An available row is a 32px button, `rounded-(--control-radius)`, `px-2.5`,
  `gap-2.5`, `text-sm`, with the 16px icon, the label truncated, and a `Kbd`
  with its letter. Hover and keyboard highlight are both `bg-accent/60`. The
  Browser row reserves 28px of right padding for its profile chevron, an
  `icon-xs ghost-muted` button at the row's right with `aria-label` **"Open
  browser in a profile"** and a 14px `ChevronDown`.
- An unavailable row is a non-button `div`, `aria-disabled="true"`,
  `cursor-default`, `opacity-50`, same geometry, wrapped in a tooltip carrying
  its hint.

Arrow keys and the letter shortcuts move the highlight and activate rows;
hovering a row sets the highlight and leaving it clears it.

The longer, sentence-form reasons live in the same file and are used by the
callers' own affordances rather than this list:

- browser: **"Browser previews are only available in the T3 Code desktop app."**
- terminal: **"Terminal surfaces are only available from a project thread."**
- files: **"Files are only available when a project is open."**
- diff: **"Diff is only available for server threads in Git repositories."**
- pull request: **"This thread's branch has no pull request yet."**
- linked items: **"This thread has no linked items."**
- device: **"Devices are only available from a thread."**
- side chat: **"Side chats start after the first message."**

## Imperative handle

`RightPanelTabsHandle.closeSelectedTabs(): boolean` — closes the selected tabs
and reports whether it did anything. The pages call it first on their
`rightPanel.close` shortcut and fall back to closing the active surface.

## Data

The tab strip itself holds no query of its own beyond:

- the device state, for a device tab's tooltip,
- the thread shell of a side-chat tab, read quietly (no subscriptions that would
  wake the thread),
- the pull request summary for a pull-request tab's glyph, seeded from the
  caller's `pullRequestStatusSeeds`,
- the preview session snapshots and the desktop overlay map, both passed in.

Everything else — surfaces, the active surface, pending surfaces, the selection
scope — is passed in by the page from the right panel store.

## Screenshot-review checklist

1. Tab height 24px, max width 144px, radius 6, gap 4 between tabs.
2. Active tab on `--accent`; idle tabs `--muted-foreground`; hover `--accent/60`.
3. Multi-selected tabs on `--primary/15` with the inset `--primary/50` ring.
4. Hovering a tab turns its icon into an X, in the same 16px box.
5. A pending surface shows the 6px dot at the icon's bottom-right.
6. Tab bar is exactly 52px tall and its right padding is 112px in inline mode
   with no layout controls.
7. The left border is present when the panel is inline and not maximized, and
   **absent** when maximized.
8. The resize handle hairline is invisible at rest, `--border` on hover,
   `--primary/60` while dragging.
9. Overflow: both scroll buttons appear, each disabling at its end, and the
   active tab is scrolled into view.
10. The empty state centres a 320px column titled "Open a surface" with eight
    rows, each with its `Kbd` letter.
11. Unavailable rows are at 50% opacity with a tooltip, not hidden.
12. The Browser row shows the profile chevron only when more than one profile
    exists.
13. The add-surface menu lists the same eight labels with their shortcuts, with
    Browser as a submenu when profiles exist.
14. A device tab's tooltip is two lines: the name, then host · version.
15. Collapsing: the content stays pinned right, the panel reaches 0px, and the
    chat beneath is uncovered rather than slid.
