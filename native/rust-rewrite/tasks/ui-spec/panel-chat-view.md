# panel-chat-view — the thread workspace frame

Read `_TOKENS.md` first: it holds the spacing scale, the radii (note `--radius` is
overridden to 8px, so `rounded-2xl` is **16px** and `rounded-3xl` is **20px**), the
font sizes, the colour tokens and the geometry custom properties this doc names.

## Files read

- `apps/web/src/components/ChatView.tsx` (4531 lines) — the frame itself
- `apps/web/src/components/ChatView.logic.ts` — `resolveDraftHeroState`, the timeline
  hold cache
- `apps/web/src/components/chat/ChatCanvas.tsx` (220) — lane measurement
- `apps/web/src/components/chat/ChatBannerLane.tsx` (64)
- `apps/web/src/components/chat/TimelineOverlays.tsx` (56) — drop overlay, scroll-to-end
- `apps/web/src/components/chat/ComposerSurface.tsx` (85)
- `apps/web/src/components/chat/ThreadFindProvider.tsx` — `ThreadFindCanvas`, `ThreadFind`
- `apps/web/src/components/chat/ThreadFindBar.tsx:33` — `THREAD_FIND_BAR_RESERVED_HEIGHT`
- `apps/web/src/components/chat/PanelLayoutControls.tsx` (286)
- `apps/web/src/lib/workspaceFocus.ts` — `workspaceAreaProps`, the F6 cycle
- `apps/web/src/index.css` — `.chat-content-lane`, `.chat-composer-lane`,
  `.chat-banner-lane`, `.chat-scroll-to-bottom`, `[data-chat-canvas] .messages-timeline-scroll`,
  `surface-glass`, `topbar-scroll-fade`, the glass tokens

## Route path

Not a route. `ChatView` is mounted by the `_chat` layout route through
`ThreadRouteView` (see `chat-layout.md` and `environmentId-threadId.md`), so it stays
mounted while `/$environmentId/$threadId` changes. It fills `SidebarInset`.

## Component tree, top to bottom

```
FileMetadataThreadProvider                      (no DOM)
└ div  relative flex min-h-0 min-w-0 flex-1 overflow-hidden bg-background
  ref=workspaceLayoutElement  ← the element ChatRightPanel's sheet is portalled into
  ├ DeviceSetupDialogHost                       (invisible unless a device setup runs; skipped when embedded)
  ├ [rightPanelControlsAtRoot] WorkspaceTitlebarControls > PanelLayoutControls
  ├ div  data-chat-column                       the chat column
  │   flex min-h-0 min-w-0 flex-col overflow-x-hidden
  │   + rightPanelMaximized ? "w-0 flex-none" : "flex-1"
  │   data-chat-column-maximized-away="true"|"false"
  │   inert when rightPanelMaximized
  │   style --chat-header-height: embedded ? 0px : var(--workspace-topbar-height)   (52px)
  │   onMouseUp=preventMiddleClickPasteOutsideEditable
  │ ├ header data-chat-header                   (omitted when embedded)
  │ │   h / min-h = var(--workspace-topbar-height) = 52px, shrink-0, items-center
  │ │   relative bg-background
  │ │   web:      pl-(--workspace-gutter-start) pr-(--workspace-gutter-end)
  │ │   electron: drag-region px-3 (12px), sm:px-5 (20px)
  │ │             + wco:pr-(--workspace-native-controls-inset) when
  │ │               reserveTitleBarControlInset && !inlineRightPanelOwnsTitleBar
  │ │   + COLLAPSED_SIDEBAR_TITLEBAR_INSET_CLASS (pads left for the 28px sidebar control
  │ │     when the sidebar is collapsed — see chat-layout.md)
  │ │   transition-[padding-left] duration-(--panel-animation-duration) ease-out,
  │ │     only under [data-panel-animations=true] and only motion-safe
  │ │ ├ [electron && rightPanelControlsAtRoot] span aria-hidden
  │ │ │     pointer-events-none fixed  top=var(--workspace-controls-top)
  │ │ │     right=var(--workspace-controls-right)  h=52px  w-28 (112px)
  │ │ │     [-webkit-app-region:no-drag]   ← carves the native controls out of the drag region
  │ │ ├ [!rightPanelControlsAtRoot && !rightPanelControlsInPanel] WorkspaceTitlebarControls
  │ │ ├ [inlineRightPanelOwnsTitleBar] ThreadPanelHeaderControl
  │ │ └ ChatHeader                               → panel-chat-header.md
  │ └ div  relative flex min-h-0 min-w-0 flex-1
  │   └ ThreadFindCanvas  (= ChatCanvas + find provider)  data-chat-canvas
  │       data-chat-workspace-drop-target="true", drag handlers
  │       detailsCardTopInset = isThreadFindActive ? 44 : 0     (36 + THREAD_DETAILS_CARD_GAP)
  │     ├ ThreadFind                             → panel-thread-find.md (FIND family)
  │     ├ [isWorkspaceFileDragActive] WorkspaceFileDropOverlay
  │     ├ ChatBannerLane
  │     ├ div  data-workspace-area="conversation" data-workspace-order=1
  │     │      role=region aria-label="Conversation" tabIndex=-1
  │     │      relative flex min-h-0 flex-1 flex-col bg-background
  │     │ ├ ThreadTimeline                        → panel-messages-timeline.md
  │     │ └ [showScrollToBottom && !isThreadFindActive] ScrollToEndButton
  │     ├ div  data-chat-composer-overlay="true"   the composer overlay
  │     │      data-workspace-area="composer" data-workspace-order=2
  │     │      (aria-label "Subagent" only when showProviderSubagentBar)
  │     │      inert while isRevertingCheckpoint
  │     │   ┌ draft-hero state:
  │     │   │   pointer-events-none absolute inset-0 z-20 flex flex-col
  │     │   │   before:basis-[max(0px,calc(50%-5rem))]   ← 50% − 80px spacer centres the card
  │     │   │   *:shrink-0
  │     │   │   @media(max-height:34rem): before:basis-[max(0px,calc(100%-12rem))]
  │     │   └ otherwise:
  │     │       pointer-events-none absolute inset-x-0 bottom-0 z-20 pt-1.5 (6px) sm:pt-2 (8px)
  │     │ └ div .chat-composer-lane w-full        (lane padding, see below)
  │     │   └ div data-chat-composer-stack="true"
  │     │        group/composer-stack pointer-events-auto relative z-10
  │     │        mx-auto w-full max-w-(--chat-content-max-width)      (736px)
  │     │     ├ [hero] div absolute inset-x-0 bottom-full
  │     │     │   └ div pb-4 (16px), 0 when a composer shoulder tab is present
  │     │     │     └ DraftHeroHeadline           → see home.md / panel-composer.md
  │     │     ├ div relative z-10                 the composer anchor
  │     │     │ ├ ChildThreadApprovals
  │     │     │ └ div relative
  │     │     │   ├ ComposerSurface.Shell contextRow={showComposerContextStrip}
  │     │     │   │ ├ ComposerSurface.Host  (inert + aria-busy while a queued edit saves)
  │     │     │   │ │ └ div relative z-10
  │     │     │   │ │   ├ [isProviderSubagent] ProviderSubagentBar
  │     │     │   │ │   └ [else] ChatComposer     → panel-composer.md
  │     │     │   │ └ div min-h-0 > div relative z-0 (data-terminal-open)
  │     │     │   │   └ [showComposerContextStrip] div pointer-events-auto
  │     │     │   │     └ BranchToolbar (+ trailing ComposerContextPermissions
  │     │     │   │        on local threads)
  │     │     │   └ [hero && banners] div absolute inset-x-0 top-full
  │     │     │        flex flex-col gap-1 pt-4 ; static at @media(max-height:34rem)
  │     │     │     └ ComposerBannerStack detached
  │     │     └ div aria-hidden                   bottom safe-area spacer
  │     │          h = calc(env(safe-area-inset-bottom) + 1rem)
  │     │          sm: calc(env(safe-area-inset-bottom) + 1.25rem)       (16px → 20px)
  │     ├ [preview] PreviewSessionSync (renders null)
  │     ├ [preview mini player] ThreadPreviewMiniPlayer
  │     └ [!embedded] BranchRestoreConfirmHost, ThreadDetailsPanel,
  │                   PullRequestThreadDialogHost
  ├ [!embedded] ChatTerminalDrawers  composerHeight=composerReservedHeight
  ├ [rightPanelPresent && !embedded] ChatRightPanel
  │     widthStorageKey = `t3code:preview-panel-width:${activeThreadKey}`
  │     sheet when shouldUsePlanSidebarSheet; sheetAnimationDurationMs = 0 when
  │     animations are off; layoutControls = RightPanelMaximizeControl + PanelLayoutControls
  │     in a `mr-px flex items-center gap-1` row
  ├ RevertConfirmHost
  ├ [!embedded] LinkPullRequestDialogHost
  ├ [!embedded && !backgroundThread] ThreadHandoffFollower
  ├ ThreadVisitWatermark
  └ ExpandedImageDialogHost
```

`ChatRightPanel` is a **sibling** of the chat column, not a child, so maximizing it
sets the chat column to `w-0 flex-none` and marks it `inert` rather than unmounting it.

### Lane geometry (index.css)

`ChatCanvas` measures its own box and three invisible probes, then publishes custom
properties on `[data-chat-canvas]`:

| property | from |
| --- | --- |
| `--chat-timeline-gutter` | scrollbar/gutter compensation for the timeline scroller |
| `--chat-lane-inset-start` / `-end` | how far the lane must move to stay centred under the open panels |
| `--html-preview-lane-offset` / `-width` | the HTML-preview lane |

The probes are rendered but invisible:
`w-(--chat-content-max-width) min-w-[40rem] box-content ps-3 sm:ps-12` (640px floor,
12px → 48px padding), `w-(--html-preview-max-width)`, `w-(--thread-details-panel-width)`
(280px). Canvas seeks any in-flight `width` CSS transition on the panels and takes the
**narrowest** width it will pass through, so the lane never overshoots mid-animation.

Rules that consume them:

```
.chat-content-lane   { margin-inline: auto; width: 100%; min-width: 0;
                       max-width: var(--chat-content-max-width); }      /* 736px */

.chat-composer-lane  { padding-inline:
                         env(safe-area-inset-left)  + 0.75rem + var(--chat-lane-inset-start)
                         env(safe-area-inset-right) + 0.75rem + var(--chat-lane-inset-end) }
                     /* the 0.75rem (12px) becomes 3rem (48px) at min-width:640px */

[data-chat-canvas] .messages-timeline-scroll {
  padding-inline: 0.75rem + var(--chat-lane-inset-*) - var(--chat-timeline-gutter);
}                    /* 0.75rem → 3rem at min-width:640px */

.chat-scroll-to-bottom,
.chat-banner-lane    { inset-inline-start: var(--chat-lane-inset-start);
                       inset-inline-end:   var(--chat-lane-inset-end); }

.messages-timeline-row-frame { padding-inline: 0; }
```

So: **timeline rows and the composer card share one 736px lane, centred in the space
left over by the open panels, with 12px of side padding below 640px and 48px at or
above it.**

### ComposerSurface glass

`Shell` is `@container/composer-surface` and `group/composer-surface`,
`mx-auto w-full max-w-(--chat-content-max-width)`, `relative isolate`. It sets:

| custom property | light | dark | themed (`html[data-theme-id]`) |
| --- | --- | --- | --- |
| `--chat-composer-drawer-inset` | `1.375rem` (22px) | same | same |
| `--chat-composer-glass-surface` | `var(--card)` | `var(--surface-raised)` | `var(--app-theme-surface-raised)` |
| `--chat-composer-outline` | `rgb(0 0 0 / 8%)` | `color-mix(in srgb, white 5%, transparent)` | `var(--app-theme-toolbar-border)` |
| `--chat-composer-highlight` | unset | `rgb(255 255 255 / 3%)` | `color-mix(in srgb, var(--app-theme-input) 12%, transparent)` |

Dark `t3-chat` overrides highlight to `color-mix(in srgb, #432d48 12%, transparent)`
and outline to `#241e28`; other dark themes use
`color-mix(in srgb, var(--app-theme-input) 30%, var(--background))` for the outline.

The glass itself is a `::before`: `inset-0 z-0 rounded-2xl` (16px),
`background: var(--chat-composer-glass-surface) / var(--glass-opacity)` (80%, 1.08 in
the fallback block), `backdrop-filter: blur(var(--glass-blur))` (12px; 16px under the
reduced-transparency media query) `saturate(var(--glass-saturation))` (1.14; 1.08
reduced). Without backdrop-filter support the colour is painted opaque.

`Host` is `relative z-10 w-full rounded-2xl shadow-composer` (`0 1px 2px rgb(0 0 0 / 5%)`;
no shadow in dark, which instead uses `--shadow-composer-dark`
`0 14px 32px -18px rgb(0 0 0 / 75%)` where referenced). Its outline is an `::after`
`inset-0 rounded-[inherit] border border-(--chat-composer-outline)`, plus a dark-only
`inset-shadow-2xs` in `--chat-composer-highlight`.

Three state swaps a port must reproduce:

1. `data-context-row` on Shell (a BranchToolbar row is present) hides Shell's glass and
   moves it onto Host's own `::before`, so the context row below the card stays bare.
2. An attached composer banner (`[data-composer-banner-surface=attached]` anywhere
   inside) hides Shell's glass, Host's shadow, Host's glass **and** Host's outline, and
   moves the glass and shadow to `ComposerSurface.Main`, whose `::after` outline turns
   on. A mobile collapsed composer inside then gets `min-h-[calc(1rem+1px)]` (17px).
3. `ContextStrip` is `surface-glass` (`background: color-mix(in srgb, var(--background)
   80%, transparent)` with the same blur/saturate), `flex w-full items-center gap-2
   overflow-x-clip px-2 pt-2 text-muted-foreground`.

### Banner lane

`ChatBannerLane` is `.chat-banner-lane pointer-events-none absolute top-0 z-30 flex
flex-col` and holds, in order, `ProviderStatusBanner` then `ThreadErrorBanner`. Both
are dismissible per session; the thread-error dismiss also clears the thread error on
the store and bumps `threadErrorBannerDismissTick`. While a banner shows,
`topFadeEnabled` on the timeline is **false** (the scroll fade would double up).

## Visible strings (verbatim)

| string | where |
| --- | --- |
| `Drop files to attach` | `WorkspaceFileDropOverlay`, a `role="status"` pill |
| `Scroll to end` | `ScrollToEndButton` |
| `{n} queued` | the scroll-to-end summary, after a `·` separator (plural form is the same string for one and other) |
| `Conversation` | `aria-label` of the conversation region |
| `Subagent` | `aria-label` of the composer region, provider-subagent threads only |
| `This connection cannot change threads.` | composer send-disabled reason, read-only connections |
| `Workspace folder missing` | send-disabled reason |
| `Preparing machine` | send-disabled reason, environment changing |
| `Rewinding conversation` | send-disabled reason, checkpoint revert in flight |
| `Sending feedback` | send-disabled reason |
| `Messages loading` | send-disabled reason, thread detail still loading |
| `Preparing worktree` | send-disabled reason, worktree setup blocks send |

The send-disabled reason is resolved in this precedence: read-only connection →
missing workspace (unless a queued-run edit is open) → thread-handoff block →
environment changing → reverting → feedback uploading → detail loading → worktree
setup → project-clone reason.

## States

**Draft hero.** `resolveDraftHeroState` (`ChatView.logic.ts:336`):

```
if (hasWorktreeSetupCard)      → false
if (backgroundSubmissionPending) → true
else isLocalDraftThread && !hasTimelineEntries && !isWorking && !draftHeroDockRequested
```

In the hero state the composer overlay goes full-bleed and a `::before` spacer of
`max(0px, 50% − 80px)` centres the card; the headline sits out of flow above it and
banners out of flow below it, so neither moves the card. Under 34rem (544px) of
viewport height the spacer becomes `max(0px, 100% − 192px)` (the card sinks toward the
bottom) and the banners return to flow. The canvas is told
`composerOverlayElement = null` in the hero state so it does not reserve room for a
docked composer.

**Populated.** Composer docked at the bottom; `pt-1.5` (6px), `sm:pt-2` (8px).
`composerReservedHeight` is published upward and used for `ChatTerminalDrawers`'
`composerHeight` and the timeline's `emptyPlaceholderInset`.

**Loading.** `threadDetailLoading` hides the timeline's empty placeholder and blocks
send with `Messages loading`.

**Right panel maximized.** Chat column `w-0 flex-none`, `inert`,
`data-chat-column-maximized-away="true"`; the maximize control stays reachable in the
panel's own title bar.

**File drag over the workspace.** `WorkspaceFileDropOverlay`: `absolute inset-2` (8px),
`z-40`, `rounded-2xl` (16px), `border-2 border-dashed border-primary/60`, fill
`bg-primary/[0.035]`. The pill inside is `rounded-full border border-primary/25
bg-background/95 px-4 py-2.5 text-sm font-medium text-foreground shadow-lg` with a
16px paperclip in `text-primary`.

**Scroll-to-end visible.** `showScrollToBottom && !isThreadFindActive`. Wrapper
`.chat-scroll-to-bottom pointer-events-none absolute z-30 flex justify-center py-1.5`
with inline `bottom: scrollToEndClearance + 4` px. Button is `size="xs"`
`variant="glass"`, `pointer-events-auto`, a 14px chevron-down, then `Scroll to end`,
then — when a summary exists — `· ` plus the summary in `text-muted-foreground`.
`onPointerDown` is prevented so the composer keeps focus.

**Thread find open.** `detailsCardTopInset` becomes 44px (36 + the details-card gap)
and the scroll-to-end button is suppressed.

**Reverting a checkpoint.** The whole composer overlay is `inert`.

## Interactions and keyboard

`ChatView` itself registers no keybinding. It wires command *labels* into children via
`shortcutLabelForCommand(keybindings, …)`:

| command id | shown on |
| --- | --- |
| `terminal.toggle` | PanelLayoutControls terminal button |
| `threadPanel.toggle` | PanelLayoutControls thread-panel button |
| `rightPanel.toggle` | PanelLayoutControls right-panel button |
| `rightPanel.toggleMaximized` | RightPanelMaximizeControl |
| terminal split / split-vertical / new / close | ChatTerminalDrawers and the panel terminal |

See `_TOKENS.md` for the full `DEFAULT_KEYBINDINGS` table.

Focus: `workspaceAreaProps` marks the F6 cycle stops. The sidebar is order 0
(`Threads`), the conversation order 1 (`Conversation`), the composer order 2. Each stop
is `tabIndex=-1` and, when labelled, `role="region"`.

Mouse: `onMouseUp` on the chat column cancels button-1 (middle) mouse-up outside an
editable, because Chromium on Linux would otherwise paste the PRIMARY selection into
the focused editable.

## Data

`ChatView` is the thread's fan-out point. Through its stores and hooks it reads:

- **`subscribeThread`** — the live projection: `turnItems`, `runs`, `messages`,
  `checkpoints`, `checkpointScopes`, `latestRun`
- **`subscribeShell`** — `activeThreadShell`: `linkOrigin.label`, `latestRun`,
  `pullRequests`, `branchPullRequest`, `hasPendingUserInput`
- **`getThreadProjection`** — the initial projection for a thread being opened
- **`dispatchCommand`** — every write (send, interrupt, resume, revert, fork, approve)
- **`getTurnDiff`** / **`getFullThreadDiff`** — `turnDiffSummaries` and the diff surface
- **`getTurnItem`** — lazy item hydration from the timeline
- **`launchThread`** — draft promotion
- **`stopWorkflow`** / **`forceStopThread`** — interrupt paths
- **`subscribeCommandOutput`** — terminal drawers and project scripts
- **`subscribePromptSuggestion`** — composer suggestion
- **`getThreadFamily`** / **`getThreadTitles`** — the parent-thread link and breadcrumb

Fields it reads off the active thread: `id`, `environmentId`, `projectId`, `title`,
`worktreePath`, `modelSelection`, `branchPullRequest`, `pullRequests`.
Off `serverConfig`: `environment.capabilities.issues`, `usageLimitSources`,
`threadFindProgressive`.

## Checklist for a screenshot reviewer

1. Header strip is exactly 52px tall, `bg-background`, with the title left of centre
   and the panel controls at the right.
2. Timeline rows and the composer card are centred in the **same** 736px lane; their
   left edges line up.
3. Side padding is 12px under a 640px window and 48px at or above it — measure the gap
   from the lane edge to the window edge, not to the scrollbar.
4. Opening the right panel slides the lane left; it must not overshoot and bounce back
   during the animation.
5. Composer card radius is 16px (not 24px), with a 1px outline at 8% black in light and
   5% white in dark.
6. With a BranchToolbar row present, the glass sits behind the **card only** — the
   context row below it is bare over the timeline.
7. With an attached banner, the card loses its own shadow and outline and the banner
   block carries them instead; no double border at the seam.
8. In the draft-hero state the composer card centres at 50% − 80px, the headline sits
   above it, and adding a notice does **not** move the card.
9. Under 544px of height the hero composer drops toward the bottom and the notice sits
   in flow.
10. Scroll-to-end button is a glass `xs` button, centred in the lane,
    `scrollToEndClearance + 4` px above the bottom, and carries `· {n} queued` when
    turns are queued.
11. Dragging files over the workspace shows an 8px-inset dashed `primary/60` frame with
    a centred `Drop files to attach` pill.
12. Maximizing the right panel collapses the chat column to zero width — nothing of the
    timeline peeks out.
13. Provider-status and thread-error banners stack top-aligned in the lane, above the
    timeline, and the timeline's top scroll fade is off while either shows.
14. F6 cycles sidebar → conversation → composer in that order.
15. Bottom spacer below the composer is 16px plus the safe-area inset, 20px at ≥640px.
