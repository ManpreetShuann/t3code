# panel-messages-timeline — the conversation list

Read `_TOKENS.md` first for the scale, radii, font sizes and colour tokens, and
`panel-chat-view.md` for the lane geometry this list sits in.

## Files read

- `apps/web/src/components/chat/ThreadTimeline.tsx` (60) — the live-data wrapper
- `apps/web/src/components/chat/MessagesTimeline.tsx` (1963)
- `apps/web/src/components/chat/MessagesTimeline.logic.ts` — minimap maths, end-state maths
- `apps/web/src/components/chat/TimelineMinimap.tsx` (≈360)
- `apps/web/src/components/chat/TimelineUserMessageRow.tsx` — the user bubble
- `apps/web/src/components/ChatView.logic.ts` — `resolveThreadSwitchTimeline`,
  `rememberReadyThreadTimeline`
- `apps/web/src/index.css` — `.messages-timeline-scroll`, `.messages-timeline-row-frame`,
  `.chat-content-lane`, `topbar-scroll-fade`, `scrollbar-gutter-both`

## Route path

None. Rendered by `ChatView` inside the `Conversation` region.

## ThreadTimeline, the wrapper

`ThreadTimeline` exists so a streaming reasoning delta re-renders **only** the list.
It subscribes to the live turn items itself and passes everything else straight
through. On a thread switch it calls `resolveThreadSwitchTimeline` and, failing that,
serves the last ready entries for that thread from a module cache
(`rememberReadyThreadTimeline`, 16 threads). Remounting `LegendList`, or giving it an
empty list first, flashes the chat pane even for a thread whose data is already cached,
so the cache is load-bearing: **a port must render the previous thread's rows until the
new thread's rows are ready, rather than render an empty list.**

## Component tree

```
TooltipProvider
├ activityAnnouncer                    (aria-live only, no layout)
└ MarkdownFindContext > TimelineRowActivityCtx
  └ TooltipScrollDismissArea  relative h-full min-h-0
       data-assistant-citation-viewport="true"   ref=timeline viewport
    ├ [citation available] AssistantSelectionToolbar
    ├ LegendList
    │   className: messages-timeline-scroll scrollbar-gutter-both h-full min-h-0
    │              overflow-x-hidden overscroll-y-contain [overflow-anchor:none]
    │              + topbar-scroll-fade when topFadeEnabled
    │   tabIndex=-1  data-workspace-focus-default
    │   estimatedItemSize=90   maintainScrollAtEndThreshold=1
    │   showsHorizontalScrollIndicator=false
    │ ├ ListHeaderComponent
    │ ├ rows (see Row kinds)
    │ └ ListFooterComponent = TimelineListFooter
    └ TimelineMinimap
```

### Row frame

Every row, every history control and the footer's approval block share one wrapper
pair:

```
div .messages-timeline-row-frame            padding-inline: 0  (index.css)
  (audio play/pause/ended capture handlers live here)
└ div .chat-content-lane                    margin-inline:auto; width:100%; min-width:0;
     data-timeline-root="true"              max-width:var(--chat-content-max-width) = 736px
     + overflow-x-clip for every kind except html-render
  └ TimelineRowContent
```

`html-render` rows are the only kind allowed to run wider than the lane.

`TimelineRowContent` is a single `div` carrying
`data-timeline-row-id`, `data-timeline-row-kind`, and for message rows
`data-message-id` and `data-message-role`. Its only own style is the bottom padding,
picked by kind:

| bottom padding | kinds |
| --- | --- |
| none | `work`, `work-live`, `work-toggle`, `thinking` (they sit in a `WorkLogBlock`), and `event` rows whose item type is `subagent` |
| `pb-1.5` = 6px | `turn-fold`, `working` |
| `pb-1` = 4px | a `message` row grouped with the next |
| `pb-2` = 8px | assistant `message` without its meta row, `worktree-setup`, `event`, `attempt-fold`, `html-render`, `sent-message`, `mcp-app`, `viewed-images` |
| `pb-4` = 16px | everything else (notably a user message, and an assistant message that shows its meta row) |

Assistant message rows and `assistant-meta` rows also carry `group/assistant`, which is
what reveals their hover action row.

### Row kinds (the full dispatch)

| kind | renderer |
| --- | --- |
| `work` | `WorkLogBlock` > `WorkGroupSection` |
| `work-live` | `WorkLogBlock` > `LiveWorkEntryTimelineRow` |
| `work-toggle` | `WorkLogBlock` > `WorkGroupToggleTimelineRow` |
| `thinking` | `WorkLogBlock` > `ThinkingTimelineRow` |
| `turn-fold` | `TurnFoldTimelineRow` |
| `attempt-fold` | `AttemptFoldTimelineRow` |
| `context-compaction` | `ContextCompactionTimelineRow` |
| `message` role `user` | `UserMessageRow` |
| `message` role `assistant` | `AssistantTimelineRow` |
| `assistant-meta` | `AssistantMetaTimelineRow` |
| `proposed-plan` | `ProposedPlanTimelineRow` |
| `html-render` | `HtmlRenderTimelineRow` |
| `sent-message` | `SentMessageTimelineRow` |
| `viewed-images` | `ViewedImagesTimelineRow` |
| `mcp-app` | `McpAppTimelineRow` |
| `working` | `WorkingTimelineRow` |
| `worktree-setup` | `WorktreeSetupTimelineRow` → `WorktreeSetupCard` |
| `event` | `V2EventTimelineRow` |

`WorkLogBlock` takes `layout` = `"group-content"` for an expanded `work` group,
`"group-header"` for an expanded toggle/live/thinking row, else `"standalone"`, plus
`continues` from the row's `continuesWorkLog`.

### Virtualization contract (reproduce these, they are visible)

- `keyExtractor` = `row.id`.
- `getItemType`: non-message rows use their kind. Message rows bucket by
  `floor(log2(text.length / 1000))`; buckets 0 and 1 share a type
  `message:{role}:{bucket}`, and anything longer gets its **own** type
  `message:{id}`. The reason is in the source: equal-length messages can differ in
  height by orders of magnitude, and a shared average causes nested-update loops.
- `estimatedItemSize` 90px.
- `maintainScrollAtEndThreshold` 1.
- `maintainScrollAtEnd` is **false** while citation positioning, while restoring a
  remembered non-end position, while an anchored end space is reserved, when live follow
  is off, or while an app row is fullscreen. Otherwise it is
  `{ animated, on: { dataChange: true, footerLayout: false, itemLayout: true, layout: true } }`,
  with `animated: true` only when the thread is working, not syncing, the user does not
  prefer reduced motion and no list identity is settling.
- `maintainVisibleContentPosition` is forced off while find is active, during citation
  positioning and during a position restore — otherwise swapping threads would anchor on
  the previous thread's header.
- `initialScrollAtEnd` unless find is active, a citation is requested, or the remembered
  position says `atEnd === false`.
- `resolveTimelineIsAtEnd` recomputes end-ness from
  `contentLength − scroll − scrollLength <= 40px`, because LegendList
  double-subtracts the composer inset and its own `isAtEnd` is only a fallback.
- Selected rows are pinned (`useSelectedTimelineRowIds`): recycling a row's container
  moves a native selection's ends onto other rows.

### Header

| condition | header |
| --- | --- |
| no parent thread, top fade on | `<div class="h-[var(--workspace-titlebar-scroll-fade-height)]" />` = 24px |
| no parent thread, top fade off | `<div class="h-3 sm:h-4" />` = 12px, 16px at ≥640px |
| parent thread | a row frame + lane with `pt-1 sm:pt-2` (4px → 8px) holding a `TimelineSystemDivider` |

The parent divider's label is the relation's own label, else `Context from` for a side
chat and `Subagent of` otherwise; its detail is the parent title, or
`{title} on {environment}` when an environment label exists; its icon is
`MessagesSquareIcon` for a side chat else `BotIcon`; its action, when the parent can be
opened, is labelled by the relation or `Open parent thread`.

### Footer

```
div
├ div ref=content                 → gap controls for the end, then `footer`, then
│                                   unmatched pending approvals in a WorkLogBlock
├ {status}                        → ThreadSyncStatus while a sync phase is shown
├ div aria-hidden h = composerInset   (0 when an anchored end space is used,
│                                      else contentInsetEndAdjustment)
└ div aria-hidden h-3 sm:h-4      = 12px, 16px at ≥640px
```

A `ResizeObserver` on the content div calls `onFooterGrow` whenever it gets **taller**,
because the list does not follow footer growth on its own.

`resolveTimelineEndInset(composerInset, canvas)`: when a floating preview overlaps the
chat and its vertical centre is in the lower half of the canvas, the end inset becomes
`max(composerInset, ceil(canvasHeight − frame.y))`, so the last rows scroll above the
preview as they do above the composer.

## Visible strings (verbatim)

| string | where |
| --- | --- |
| `Send a message to start the conversation.` | the empty state |
| `Load earlier turns` | history control (also its `aria-label`) |
| `Loading earlier turns…` | the same control while loading |
| `Load skipped turns` | a history gap divider |
| `Loading skipped turns…` | that divider while loading |
| `Context from` | parent divider label, side chat |
| `Subagent of` | parent divider label, subagent |
| `Open parent thread` | parent divider action |
| `{title} on {environment}` | parent divider detail with an environment label |
| `Context compacted {before} → {after} tokens` | compaction separator, no title |
| `{title} {before} → {after} tokens` | compaction separator with a title |
| `Couldn't load work. Click to retry.` | appended after a fold's label as ` · {error}` |
| `Loading work history` | the skeleton's `aria-label` |
| `Cut off by a steer` | attempt-fold row |
| `Previous turn` / `Next turn` | minimap navigation buttons |

The `→` in the compaction row is an `ArrowRightIcon` at `size-3` (12px), not a literal
character, and the server's failure text is appended after a `·` separator
(`&middot;`) at `opacity-80`.

## States

**Empty, placeholder allowed.** A full-height centred box,
`flex h-full items-center justify-center ps-(--chat-lane-inset-start)
pe-(--chat-lane-inset-end)` with inline `padding-bottom: emptyPlaceholderInset` (the
composer's reserved height), holding `<p class="text-sm text-muted-foreground">Send a
message to start the conversation.</p>`.

**Empty, placeholder hidden** (draft-hero state, or the thread detail still loading).
`<div class="h-full min-h-0" data-timeline-loading="true" />` — nothing at all, so the
hero composer owns the view.

**History available.** `TimelineHistoryControl` renders nothing when there is no more
history and no error. Otherwise a row frame + `chat-content-lane flex flex-col gap-1.5
pb-2` (6px gap, 8px bottom) holding a `TimelineHistoryDivider` and, on error, a
`<p role="status" class="wrap-anywhere text-center text-muted-foreground text-xs">`
with the resolved thread error text.

**History gap.** `TimelineHistoryGap` sits *before* the row it precedes, in a row frame
+ `chat-content-lane pb-4`, with a **dashed** divider.

**TimelineHistoryDivider** is a full-width button,
`flex w-full cursor-pointer items-center gap-3 (12px) py-1.5 (6px)
text-muted-foreground text-xs (12px/16) hover:text-foreground
focus-visible:outline-2 focus-visible:outline-ring disabled:cursor-default`,
with a 1px rule either side (`h-px flex-1`): solid `bg-border/70` normally,
`border-t border-dashed border-border/70` in the dashed variant. The label span is
`shrink-0`.

**Context compaction.** A `role="separator"` row,
`mx-auto flex w-full max-w-(--chat-content-max-width) items-center gap-3 py-1 text-xs`,
`text-muted-foreground` normally and `text-destructive` when the compaction failed.
Rules either side are `h-px flex-1`, `bg-border/70` or `bg-destructive/30`. The icon is
`Minimize2Icon size-3`, or `CircleAlertIcon size-3 shrink-0` on failure. While active
the label is duplicated under an `ActivityShimmerOverlay`. `aria-label` is the plain
label, or `{label}: {failure}`.

**Turn fold.** `group/timeline-row border-b border-border/60 pb-2 (8px) pe-0.5 (2px)
pt-1 (4px)`; inside, `relative flex items-center gap-1`. The toggle is
`flex cursor-pointer select-none items-center gap-1 rounded-md (6px) px-1 text-sm
leading-relaxed text-muted-foreground tabular-nums transition-colors
hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset
focus-visible:ring-ring/70`, with `aria-expanded`, `aria-busy` while loading and
`data-scroll-anchor-ignore`. Chevron is `ChevronDownIcon` when expanded else
`ChevronRightIcon`, `size-3.5` (14px). A `TimelineRowTimestamp` is pushed right with
`ms-auto`. While deferred work loads, a `WorkHistorySkeleton` follows.

**Attempt fold.** A full-width button,
`flex w-full cursor-pointer select-none items-center gap-2 rounded-md (6px)
border border-border/60 bg-muted/20 px-2.5 (10px) py-2 (8px) text-left
transition-colors hover:bg-muted/35 focus-visible:ring-2 focus-visible:ring-inset
focus-visible:ring-ring/70`, carrying `data-superseded-attempt-id`. A 14px muted
chevron, then the label in `text-xs font-medium text-foreground/80`, then
`Cut off by a steer` in `text-2xs` (11px/16) `text-muted-foreground`.

**WorkHistorySkeleton.** `role="status" aria-label="Loading work history"`,
`space-y-2 px-1 pb-1 pt-3`, three rows of `flex items-center gap-2`: a `size-3` (12px)
square skeleton, then a pill skeleton `h-2.5` (10px) at widths `2/5`, `3/5`, `1/3`.

**Deferred work loading** (`useDeferredWorkLoading`): expanding a fold whose work is
server-side fires one `thread.loadEarlierHistory` per deferred anchor id. On failure the
label gains ` · Couldn't load work. Click to retry.` and the next click retries instead
of collapsing. An expanded fold restored on mount loads its anchors automatically.

**User message bubble.** `relative min-w-0 max-w-[80%] rounded-2xl` (16px)
`text-message-foreground`, filled `bg-message` (`--color-message: var(--message-surface)`,
which in light is `color-mix(in srgb, var(--color-zinc-200) 55%, var(--color-zinc-100))`)
— but **not** filled when the message is media-only, file-cards-only or audio-only.
`p-3` (12px) unless folded or one of those three. Grouping squares the corners:
`rounded-tr-md` (6px) when media sits above the text or the row is grouped with the
previous, `rounded-br-md` when grouped with the next. A folded, expanded bubble is
`w-full`. The folded body is `px-3 pb-3` and `max-h-96` (384px) `overflow-auto` — unless
find is active, in which case the clamp is dropped so find can reach the text; a folded
message stays mounted but `hidden` while find is open, because find reads the DOM.
Author heading is `You`, or `{name} (guest)`, or the sender label when folded. The
action row is `opacity-0 … group-hover:opacity-100`.

**Minimap.** Hidden entirely below 2 items. Container
`group/minimap pointer-events-none absolute bottom-0 left-0
top-[calc(-1*var(--chat-header-height,0px))] z-40 w-18` (72px) — it reaches up over the
chat header. With a persistent gutter it is `opacity-100`; otherwise
`hidden opacity-0 transition-opacity duration-150 hover:opacity-100
focus-within:opacity-100` and only `block` under `@media(pointer:fine)` — **so it never
appears on a touch-only device.** Rail height is
`min({(items − 1) × 8}px, max(4rem, calc(100% − 14.75rem)))`, centred with
`absolute top-1/2 -translate-y-1/2`. Each strip is `h-0.5 w-6` (2px × 24px),
`rounded-full`, `origin-left`, `-translate-y-1/2`, at
`top: index / (markCount − 1) × 100%`. Fill is `bg-muted-foreground/60` for the active
mark else `bg-muted-foreground/25`; an in-view strip adds an `::after` at
`bg-foreground/55`. The hover fisheye scales **x only**: 1 at the cursor, 0.667 one
away, 0.417 two away, 0.333 beyond — transform and opacity only, deliberately, because
the whole band re-animates on every scroll tick. Strips merge when marks would land
closer than 5px: `markCount = min(items, max(2, floor(railHeight / 5) + 1))`. The
preview card is `absolute left-8 (32px) w-80 (320px) -translate-y-1/2`, a
`dropdown-glass rounded-xl (12px) p-3 text-popover-foreground shadow-xl shadow-black/25`
with a one-line `text-sm font-medium leading-5` title and a
`mt-1 max-h-[3.75rem] (60px) overflow-hidden text-muted-foreground text-sm leading-5`
body. Navigation buttons sit `left-1 -translate-x-1/2`, `bottom-[calc(100%+6px)]` above
and `top-[calc(100%+6px)]` below, `opacity-0` until hover or focus-within, as
`size="icon-micro" variant="ghost-muted"` buttons with a 16px chevron in
`text-foreground/90`. Selecting a mark scrolls to its row index with
`viewOffset: 24` (`TIMELINE_MINIMAP_TARGET_OFFSET`), animated unless reduced motion.
Persistent gutter width is 48px.

**Top scroll fade.** `topbar-scroll-fade` masks the top
`var(--workspace-titlebar-scroll-fade-height)` (24px) with a gradient from fully
transparent to opaque through 10%/30%/58%/82%/96% stops, and keeps a full-opacity band
for the `var(--app-scrollbar-width)` (6px) scrollbar column so the thumb is not faded.
It is **off** whenever a banner occupies the top of the lane.

## Interactions and keyboard

| input | effect |
| --- | --- |
| `Tab` / F6 into the conversation | focuses the scroller itself (`tabIndex=-1`, `data-workspace-focus-default`); keyboard scrolling then moves only the focused element |
| click a history divider | load earlier turns, or load that gap |
| click a turn/attempt fold | expand or collapse; retry a failed work load |
| hover an assistant or user row | reveals that row's action buttons |
| select text across rows | selected rows are pinned so recycling cannot move the selection |
| minimap hover / `ArrowUp` `ArrowDown` `Home` `End` | moves the active mark |
| minimap `Enter` or `Space` | scrolls to that row with a 24px offset |
| minimap previous/next buttons | step a turn |
| wheel over the minimap | forwarded to the timeline scroller |
| scroll | updates end-ness, schedules a minimap refresh, remembers the position |

No keybinding is registered in this file; thread-level shortcuts live in `_TOKENS.md`.

## Data

Props come from `ChatView`; the list itself reads:

| RPC tag | used for | fields |
| --- | --- | --- |
| `subscribeThread` | live turn items (through `ThreadTimeline`) | `turnItems`, `runs`, `messages` |
| `dispatchCommand` → `thread.loadEarlierHistory` | deferred fold work and the history controls | `{ threadId, workAnchorId }` |
| `getOlderSettledThreads` / `getTurnItem` | history paging and lazy item hydration | per the history controls |
| `getTurnDiff` | `turnDiffSummaries` on rows | per run |

Row-level reads: `row.message.{id, role, text}`, `row.runId`, `row.attemptId`,
`row.createdAt`, `row.label`, `row.expanded`, `row.deferredWorkItemIds`,
`row.tokenCounts.{before, after}`, `row.failed`, `row.failure`, `row.active`,
`row.groupedWithPrevious`, `row.groupedWithNext`, `row.showAssistantMeta`,
`row.continuesWorkLog`, `row.snapshot.setupScript.terminalId`.
Settings read: `timestampFormat`, the screen-reader announcement level,
`prefers-reduced-motion`.

Persistence: `readTimelinePosition(identity)` restores `atEnd`, the scroll offset and
`disclosures.workGroupState` (`scrollPositions` map and `expandedEntries` set) per
thread identity.

## Checklist for a screenshot reviewer

1. Every row's content is capped at 736px and centred; only an HTML-render row may run
   wider.
2. Row bottom gaps: 16px after a user message, 8px after a bare assistant message, 4px
   between grouped messages, 6px after a turn fold, none between work-log rows.
3. List header is 24px with the top fade on, 12px (16px at ≥640px) with it off.
4. The top 24px of the scroller fades out, but the scrollbar column does **not** fade.
5. With a provider or error banner showing, the top fade is gone.
6. Empty thread shows one line of 14px muted text, vertically centred in the space left
   above the composer.
7. A draft-hero thread shows **nothing** in the timeline — no empty-state line.
8. `Load earlier turns` is a centred 12px muted label with a 1px `border/70` rule on
   each side and a 12px gap; a skipped-turns gap uses the **dashed** rule.
9. A compaction separator is a 12px muted rule-label-rule row with a 12px minimize icon
   and an arrow glyph between the token counts; failures turn it `destructive` with
   `destructive/30` rules.
10. A turn fold has a 1px `border/60` bottom rule, a 14px chevron that flips down when
    expanded, and its timestamp hard right.
11. An attempt fold is a bordered `muted/20` button whose hover is `muted/35`, with
    `Cut off by a steer` in 11px muted text after the label.
12. Expanding a fold with server-side work shows three skeleton rows (12px square + a
    10px pill at 2/5, 3/5, 1/3 width) before the work appears.
13. User bubbles are 16px-radius, at most 80% of the lane, filled `--message-surface`,
    with the inner corner squared to 6px where messages group.
14. A media-only or file-only user bubble has **no** fill and no 12px padding.
15. The minimap is a 72px column of 2×24px pills on the left, absent on touch devices,
    fading in on hover unless the gutter is persistent, with an x-only fisheye around
    the cursor.
16. Clicking a minimap mark lands that row 24px below the top of the scroller.
17. Streaming a long reply keeps the view pinned to the end and animates the scroll only
    while the thread is working and reduced motion is off.
