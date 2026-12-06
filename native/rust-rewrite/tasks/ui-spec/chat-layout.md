# `chat-layout` — the app shell (sidebar + inset + window controls)

Family: SHELL. Read `_TOKENS.md` first. The thread list that fills the sidebar
is `panel-sidebar.md`.

## Originals read

- `apps/web/src/routes/_chat.tsx` (59 lines) — the layout route
- `apps/web/src/components/AppSidebarLayout.tsx` (511 lines)
- `apps/web/src/components/ui/sidebar.tsx` (1046 lines) — the primitives
- `apps/web/src/components/threadSidebarWidth.ts`
- `apps/web/src/components/sidebar/SidebarChrome.tsx` (328 lines)
- `apps/web/src/components/sidebar/mainAppLocation.ts`
- `packages/shared/src/keybindings.ts`

Route path: `/_chat` — a pathless layout route. Every `_chat.*` route renders
inside it. `beforeLoad` redirects to `/pair` (replace) unless the auth gate is
`authenticated` or `hosted-static`, and returns
`appModalPage = isAppModalPage(pathname)` into the route context.

## Component tree as rendered

```
PanelAnimationSuppressionProvider
└── SidebarProvider                       div[data-slot=sidebar-wrapper]
    │   class: group/sidebar-wrapper flex min-h-svh w-full
    │   plus h-dvh! min-h-0!  (AppSidebarLayout overrides min-h-svh)
    │   data-sidebar-state = "expanded" | "collapsed"
    │   data-panel-animations = "true" | "false"
    │   localStorage key: chat_thread_sidebar_open
    │   style: --sidebar-width, --sidebar-width-icon: 48px (3rem),
    │          --panel-animation-duration, --workspace-titlebar-content-left,
    │          and on macOS desktop out of fullscreen
    │          --workspace-controls-left: var(--desktop-window-controls-inset, 90px)
    ├── SidebarBrandWidthProbe            (showSidebar only) invisible, fixed 0,0
    ├── Sidebar  side=left collapsible=offcanvas data-app-sidebar
    │   role=navigation aria-label="Threads"
    │   ├── div[data-slot=sidebar-gap]        width spacer in the flex row
    │   ├── div[data-slot=sidebar-container]  fixed, inset-y-0, z-10
    │   │   └── div[data-slot=sidebar-inner]
    │   │       └── ThreadSidebar  -> panel-sidebar.md
    │   └── SidebarRail                      the drag handle
    ├── {children}                        the route's SidebarInset
    ├── BackgroundThreadAnnouncer          aria-live only
    ├── SidebarControl                     fixed overlay, z-50
    └── HistorySwipeNavigation             Electron only, no visual
```

The `_chat` route's own body (`_chat.tsx:12-31`) is what fills `{children}`:

```
shownTarget?.kind === "server" && !modalOpen  -> ThreadLinkPrompt
shownTarget                                   -> ThreadRouteView(target, background=modalOpen)
modalOpen                                     -> SidebarInset class="h-dvh"   (an empty inset behind the modal)
otherwise                                     -> Outlet
modalOpen                                     -> Outlet  (rendered *after*, as the modal)
                                              -> GlobalVoiceInputIndicator hidden={modalOpen}
```

Both the thread route and the modal route are rendered here on purpose, so
promoting a draft to a real thread keeps the same `ChatView` mounted.

## Geometry

### Sidebar width

`threadSidebarWidth.ts`:

| Constant | px |
| --- | --- |
| default width | 256 (`16 * 16`) |
| minimum width | 208 (`13 * 16`), raised to `ceil(brandWidth)` if the brand is wider |
| main content minimum | 640 (`40 * 16`) |
| maximum width | `max(minimum, floor(viewportWidth) - 640)` |

Persisted to `localStorage["chat_thread_sidebar_width"]` as a finite number. A
stored width is clamped up to the 208px minimum on read but **not** down to the
maximum on read; the clamp to maximum happens when the provider sets
`--sidebar-width`. A read failure logs `"Could not read persisted thread sidebar
width."` and falls back to 256.

`shouldAcceptWidth` refuses a widening drag that would leave the wrapper less
than 640px of content: `nextWidth <= currentWidth || wrapper.clientWidth -
nextWidth >= 640`. Shrinking is always accepted.

`collapseOnResize: true`, and `SIDEBAR_COLLAPSE_DRAG_RATIO = 0.75`: dragging the
rail below 75% of the minimum width collapses the sidebar instead of clamping.
When collapsed offcanvas on the left with `collapseOnResize`, a
`SidebarRestoreHandle` appears: `fixed top-1/2 left-[8px] z-41 h-16 w-[16px]
-translate-y-1/2` (64px tall, 16px wide, 8px from the left edge, vertically
centred), marked `[-webkit-app-region:no-drag]`.

Double-clicking `SidebarRail` clears the stored width and resets to 256px
(`resetSidebarWidth`); a clear failure logs `"Could not clear persisted thread
sidebar width."`.

### Sidebar container

Expanded: `fixed inset-y-0 left-0 z-10 h-svh w-(--sidebar-width)`, `md:flex`
(hidden below 768px, where the mobile sheet takes over), right border 1px
`--sidebar-border`. Collapsed offcanvas: `left: calc(var(--sidebar-width) * -1)`
and the gap element goes to `w-0`, and the whole `[data-slot=sidebar]` gets
`inert`.

Transitions, only while `[data-panel-animations=true]`: the gap animates `width`,
the container animates `left,right,width`, both for `var(--panel-animation-duration)`
with `ease-out`.

`sidebar-inner`: `flex h-full w-full flex-col bg-sidebar surface-grain`.

### Mobile (viewport ≤ 767px, `SIDEBAR_MOBILE_QUERY`)

The sidebar becomes a `Sheet` sliding from the left, width
`calc(100vw - var(--spacing) * 3)` = `100vw - 12px`, `max-w-none`,
`bg-sidebar surface-grain p-0`, no close button. Children stay mounted while
closed so their window shortcuts (thread jumps) keep working. The sheet's
`SheetHeader` is `sr-only` with title = the sidebar's `aria-label` (**"Threads"**,
falling back to **"Sidebar"**) and description **"Displays the mobile sidebar."**.
Inner wrapper adds `pb-safe pt-safe` and `pl-safe` (left side). Below `sm`,
`--workspace-titlebar-control-size` is raised to 32px.

### SidebarInset — the content pane

`<main>` `relative flex min-w-0 w-full flex-1 flex-col bg-background
surface-grain`. Under `variant=inset` at `md` and up it gains `m-2` (8px),
`ms-0`, `rounded-xl` (12px), `shadow-sm/5`; the app shell uses the default
variant, so none of that applies.

### SidebarRail — the resize handle

`absolute inset-y-0 z-20 w-4` (16px), `-translate-x-1/2`, on the left side
`-right-4`. `hidden sm:flex`. Its `::after` is a 2px vertical line at
`left-1/2`, `inset-y-0`, which paints `bg-sidebar-border` on hover. Pointer
events are off while collapsed offcanvas.

### SidebarControl — the floating toggle

`div[data-sidebar-control]` `pointer-events-none fixed z-50 ml-px flex
items-center`, positioned at `left: var(--workspace-controls-left)`,
`top: var(--workspace-controls-top)`, height `var(--workspace-topbar-height)`
(52px). Hidden entirely while the mobile sidebar sheet is mounted.

Inside, when `showSidebar`: a `SidebarTrigger` with `pointer-events-auto`, size
`size-[var(--workspace-titlebar-control-size)]` = 28px square (32px below `sm`),
`[-webkit-app-region:no-drag]`, `aria-pressed` = sidebar visible. Icon 16px:
`PanelLeftCloseIcon` when open, `PanelLeftIcon` when closed. Variant is
`media-navigation` when the sidebar is visible over a stage backdrop, otherwise
`ghost`.

`--workspace-controls-left` defaults to `calc(env(safe-area-inset-left) + 12px)`.
On macOS Electron out of fullscreen it becomes
`var(--desktop-window-controls-inset, 90px)` so the toggle clears the traffic
lights. Under Window Controls Overlay (`.wco`), `index.css:164-180` re-derives
all four of `--native-titlebar-height`, `--workspace-topbar-height`
(`max(40px, env(titlebar-area-height, 52px))`), `--workspace-controls-top`
(`env(titlebar-area-y)`), `--workspace-controls-left`
(`env(titlebar-area-x) + 12px`) and `--workspace-native-controls-inset`.

The macOS fullscreen state comes from `window.desktopBridge.getWindowFullscreenState()`
plus `onWindowFullscreenStateChange`; the synchronous read is cached until the
subscription takes over, and re-read once on subscribe because the window may
have changed between first render and subscription.

## Sidebar chrome header (`SidebarChromeHeader`)

The strip at the top of the sidebar, above the thread list.

`relative flex h-[var(--workspace-topbar-height)] shrink-0 flex-row items-center
gap-2 pr-3` — 52px tall, 8px gap, 12px right padding. On Electron it also gets
`drag-region`, so the whole strip drags the window.

- optional `SidebarStageBackdrop` behind everything, when the environment has a
  stage label and the identification mode asks for a backdrop.
- a mobile-only (`md:hidden`) `SidebarTrigger`, offset by
  `top: calc(var(--workspace-controls-top) - env(safe-area-inset-top))` and
  `margin-left: calc(var(--workspace-controls-left) + 1px - env(safe-area-inset-left))`,
  `aria-label` **"Toggle main sidebar"**.
- the main row: `relative z-10 flex h-8 min-w-0 flex-1 flex-wrap content-start
  items-center gap-x-2 overflow-hidden py-0.5` — 32px tall, 8px column gap, 2px
  vertical padding.
  - brand group `flex shrink-0 items-center gap-1` (4px):
    - `SidebarBrand`: a `Link to="/"`, `aria-label` **"T3 Code home"**,
      `ml-[var(--workspace-titlebar-content-left)] hidden h-7 w-fit min-w-0
      shrink-0 items-center overflow-hidden rounded-md outline-hidden ring-ring
      focus-visible:ring-2 focus-visible:ring-inset md:flex` — 28px tall, 6px
      radius, shown only at `md` and up. Text is `text-white` over a backdrop,
      else `text-foreground`.
      - `SidebarBrandMark`: `inline-flex min-w-0 items-baseline gap-1 text-sm
        font-medium tracking-tight`. A `T3Wordmark` SVG with `aria-label="T3"`,
        height `1cap`, auto width; then the literal string `"Code"` truncated,
        `text-white/70` over a backdrop else `text-muted-foreground`, with
        `[text-box:trim-both cap alphabetic]` and `py-1` where that is supported.
    - Electron only, `hidden md:flex`: back and forward buttons, `size="icon-sm"`
      (28px at `sm`+), icon 14px (`size-3.5`), `[-webkit-app-region:no-drag]`,
      variant `media-navigation` over a backdrop else `ghost`.
      `aria-label` **"Go back"** / **"Go forward"**, tooltip on `side="bottom"`
      reading `"Go back (⌘[)"` style — the label plus ` (shortcut)` when a
      shortcut resolves. Disabled when `useCanNavigateHistory(direction)` is false.
  - optional environment pill: wrapper `ml-1 flex h-7 items-center`, a
    `Badge size="sm" variant="secondary"` with `data-environment-identification="pill"`
    whose text is `resolveEnvironmentIdentificationPillLabel(stageLabel)`. Shown
    only when the identification mode is `"pill"`.

`SidebarBrandWidthProbe` measures the brand at its natural width so the sidebar
minimum can never clip it: `pointer-events-none invisible fixed top-0 left-0
flex w-max border-r border-transparent pr-3`, inner
`ml-[var(--workspace-titlebar-content-left)] flex gap-1` holding the brand mark
and, on Electron, a `w-[calc(2*var(--workspace-titlebar-control-size))]` (56px)
stand-in for the two history buttons. Measured with a `ResizeObserver` on
`borderBoxSize[0].inlineSize`.

## Sidebar chrome footer (`SidebarChromeFooter`)

`SidebarFooter` is `flex flex-col gap-2 p-2` (8px gap, 8px padding).

1. a stack `-mb-1 flex flex-col gap-2 empty:hidden` (-4px bottom margin, half
   the footer gap, because the icon buttons below already have space above
   them): `SidebarHostPressureWarning`, `SidebarProviderUpdatePill`,
   `SidebarUpdateArchitectureWarning`. Collapses to nothing when all three are
   empty.
2. `SidebarUtilityMenu`: `SidebarMenu` with `flex-row items-center`.

### Utility menu states

On a utility page (`isSidebarUtilityPage(pathname)`): a single full-width item
`min-w-0 flex-1`, a `SidebarMenuButton` with an `ArrowLeftIcon` and the text
**"Back"**, navigating back to the main app.

Otherwise, a row of icon-only `SidebarMenuButton size="icon"` items, each with a
`SharedTooltipTrigger` label and a matching `aria-label`:

| Icon | Label | Goes to |
| --- | --- | --- |
| `SettingsIcon` | **"Settings"** | `/settings` |
| `PullRequestGlyph.pullRequest` | **"Pull requests"** | `/pull-requests` with `readPullRequestListPreferences()` as search |
| `IssueGlyph.issue` | **"Issues"** | `/issues` with `readIssueListPreferences()` as search |
| `ChartNoAxesColumnIcon` | **"Usage"** | `/usage` |

Pull requests appears only when `usePullRequestsSupported()`, Issues only when
`useIssuesSupported()`. The Issues string carries the translator context
`"sidebar link to the list of issues"`.

Then, in both states, `SidebarThreadUndoNotice` and `SidebarUpdatePill`.

Every utility click closes the mobile sidebar sheet first (`setOpenMobile(false)`
when `isMobile`), except Usage, which does the same thing inline.

## Interactions and keyboard shortcuts

Registered by `registerAppShellCommands` on the `SidebarControl` div, so they
live exactly as long as the shell. The registration callback is created once in
`useState` so re-renders never re-register.

### Sidebar toggle

A `window` `keydown` listener in the **capture** phase, installed only when
`showSidebar` — a hidden sidebar would otherwise save a toggle that does nothing.
Skips the event when: already `defaultPrevented`; the target is inside
`[data-keybinding-capture]` (the keybindings settings capture field); or the
event is a rich-text bold shortcut with a selection inside
`[data-composer-rich-text="true"]`, because the composer claims `Mod+B` for bold
there and only there. Otherwise `isSidebarToggleShortcut` is evaluated with the
context `{terminalFocus, previewFocus, terminalOpen, previewOpen,
rightPanelOpen, usagePageOpen}` and the toggle fires with
`preventDefault` + `stopPropagation`.

Also wired to the desktop menu: `desktopBridge.onMenuAction("sidebar.toggle")`.

Default binding `mod+b`.

### Navigation history

Capture phase, skipped inside `[data-keybinding-capture]`.
`navigation.back` → `window.history.back()`, `navigation.forward` →
`window.history.forward()`, both `preventDefault` + `stopPropagation`.
Defaults `mod+[` / `mod+]` when `!terminalFocus`.

### Workspace focus ring

Capture phase, so `F6` also escapes widgets that swallow keys such as the
terminal. `workspace.focusNext` / `workspace.focusPrevious` call
`moveWorkspaceFocus(±1)`. Composing IME events are ignored. Inside a dialog the
move is refused but the key is still consumed. Menu actions of the same names
call `moveWorkspaceFocus(±1, "panel")`, because a focused desktop browser view
forwards keys while its renderer focus is stale.

The focus ring's areas are declared with `workspaceAreaProps(name, index, label)`.
The sidebar is `("sidebar", 0, "Threads")`; the home screen is
`("home", 1, "Home")`.

Defaults `f6` / `shift+f6`, plus `mod+f6` / `mod+shift+f6` because some browsers
keep plain F6 for their own toolbars.

### Pull requests Escape

An `observe` handler, so it runs after every other scope has had its chance.
Fires only when the event was not consumed, is not a repeat, is not composing,
is `Escape`, and the pathname is exactly `/pull-requests`. It blurs the active
element, then `window.history.back()` if there is history
(`location.state.__TSR_index !== 0`), else navigates to `/`.

### Thread undo (`mod+z`)

Capture phase so it beats the composer's own undo. Active only while the thread
sidebar is shown (`!isAppModalPage(pathname)`).

- A held key undoes **once**: the first keydown undoes, stores `event.code` in
  module-level `heldUndoKey`, and every `event.repeat` with that same code is
  swallowed. Module state, because undoing an archive navigates and the hold has
  to survive that re-render.
- A modifier tapped mid-hold would otherwise leave the held key repeating, so
  any non-modifier key clears `heldUndoKey`.
- `editableFocus` in the resolve context is `isEditableFocused(target) &&
  !(sidebarVisible && threadUndoClaimsShortcut())`: a collapsed sidebar hides the
  notice, so text fields keep their own undo.
- Refused while the command palette or the model picker is open.
- `undoLatestThreadAction()` returning false falls through to the editor.
- A `window` `input` listener (capture) calls `releaseThreadUndoShortcut()`,
  because a menu paste, dictation or drop edits text with no keypress.

Sidebar visibility is read off the DOM —
`closest('[data-slot="sidebar-wrapper"]').getAttribute("data-sidebar-state") === "expanded"`
— so the committed state is what a key sees, not a stale render.

### Settings menu action

`registerMenuAction("open-settings")` navigates to `/settings` unless the
pathname already matches `/^\/settings(\/|$)/`.

### Thread-find retention

`_chat.tsx` calls `retainThreadFindForRoute({modalPage, threadRef})` on route
enter and stay, and `{modalPage: false, threadRef: null}` on leave. Every match
carries the whole location's params, so this layout sees the thread route's
`environmentId` / `threadId` too.

## Data

No RPC calls of its own. Atoms and stores it reads:

- `primaryServerKeybindingsAtom` (`state/server`) — the resolved keybinding
  config; read both reactively and, inside the undo handler, synchronously
  through `appAtomRegistry.get`.
- `useRightPanelStore` → `selectActiveRightPanel`, `isRightPanelOpen` — keyed by
  thread ref; gives `previewOpen` and `rightPanelOpen` context flags.
- `useTerminalUiStateStore` → `selectThreadTerminalUiState(...).terminalOpen`.
- `useEnvironmentIdentificationMode()` (client settings) — `"pill"` or not.
- `usePanelAnimationSettings()` → `{active, durationMs}`;
  `usePanelNavigationSuppression(pathname)`.
- `useSidebarStageBackdropVariant`, `useEnvironmentStageLabel`.
- `usePullRequestsSupported()`, `useIssuesSupported()` (`state/environments`).
- `useCanNavigateHistory(direction)` (`navigationHistory`).
- `useShownThreadRouteTarget()` → `{shownTarget, modalOpen}`;
  `resolveThreadRouteTarget(params)`, `resolveThreadRouteRef(params)`.
- `localStorage`: `chat_thread_sidebar_open` (provider state),
  `chat_thread_sidebar_width`.

## Checklist

1. Sidebar resting width 256px; minimum 208px or the brand's width, whichever is
   larger; maximum `viewport - 640px`.
2. Dragging the rail cannot squeeze the content pane below 640px, but shrinking
   the sidebar always works.
3. Dragging below 75% of the minimum collapses rather than clamps, and the 64×16px
   restore handle appears 8px from the left edge, vertically centred.
4. Double-clicking the rail resets to 256px and forgets the stored width.
5. Width and open/closed survive a restart (two separate localStorage keys).
6. Sidebar chrome header is 52px tall with 12px right padding; the brand row is
   28px tall and hidden below 768px.
7. The floating toggle is 28px square (32px below `sm`), sits at the topbar
   height, and shifts right to clear macOS traffic lights out of fullscreen.
8. Toggle icon swaps between panel-left-close (open) and panel-left (closed), and
   carries `aria-pressed`.
9. Below 768px the sidebar is a left sheet `100vw - 12px` wide with no close
   button, and the floating toggle disappears while it is mounted.
10. Collapsing animates gap width and container `left` only while panel
    animations are on, for the configured duration.
11. `mod+b` toggles, but does nothing inside the keybindings capture field and
    nothing when it is a bold shortcut with a selection in the rich-text composer.
12. `mod+z` undoes one thread action per key hold, not once per repeat, and still
    works right after the undo navigates.
13. `Escape` on `/pull-requests` leaves the page only when no other scope took
    the key.
14. `F6` moves the workspace focus ring even from inside the terminal; the
    sidebar announces itself as "Threads", the home pane as "Home".
15. Footer collapses the warning stack to zero height when all three warnings are
    empty, and shows only "Back" on a utility page.
