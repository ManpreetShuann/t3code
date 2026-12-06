# `panel-thread-find` — find in thread

Family: FIND. Read `_TOKENS.md` first, then `panel-messages-timeline.md` for the
timeline this bar floats over and `overlay-command-palette.md` for the search
that hands a query to it.

## Originals read

- `apps/web/src/components/chat/ThreadFindBar.tsx` (156 lines)
- `apps/web/src/components/chat/ThreadFindProvider.tsx` (48 lines)
- `apps/web/src/components/chat/threadFind.ts` (50 lines)
- `apps/web/src/components/chat/threadFindStore.ts` (214 lines)
- `apps/web/src/components/chat/useThreadFind.ts` (367 lines)
- `apps/web/src/components/chat/useThreadFindNavigation.ts` (321 lines)
- `apps/web/src/components/chat/threadFindHighlights.ts` (422 lines)
- `apps/web/src/components/ui/input-group.tsx`
- `apps/web/src/index.css:442-458` — `::highlight(t3-thread-find)` and
  `::highlight(t3-thread-find-active)`; `index.css:141` —
  `--thread-details-panel-width`
- `apps/web/src/components/chat/threadDetailsCardLayout.ts` —
  `THREAD_DETAILS_CARD_GAP`
- `packages/contracts/src/orchestrationV2.ts:4911-4960`
- `packages/shared/src/keybindings.ts:120`

Not a route. A floating bar over the chat canvas, mounted by
`ThreadFindCanvas` → `ThreadFindProvider` → `ThreadFind`, plus highlight ranges
painted into the timeline's own DOM.

## Why it is split into a provider

`ThreadFindProvider` owns the search state **below** the chat view and passes it
down through two contexts, one for the bar and one for the timeline. The comment
states the reason: cycling matches must not re-render the composer or the panels.
A port that hangs find state off the chat view will repaint the composer on every
Enter.

## Geometry

```
div [data-thread-find-bar]
    absolute, top 12, right 12, z-40
    width min(var(--thread-details-panel-width), 100% - 24px)   → min(280px, …)
    opacity transition 150ms ease-out, from 0 on first paint
    (no transition under prefers-reduced-motion)
└── InputGroup variant="popover" size="lg" role="search" aria-label="Find in thread"
    ├── InputGroupInput type="search" size="sm"
    └── InputGroupAddon align="inline-end" inset="pill"
        ├── span aria-live="polite" sr-only        {announcement}
        ├── span aria-hidden, min-w 40, text-center, text-xs 12px, tabular-nums
        ├── Button xs ghost          "Retry"           (error only)
        ├── Button icon-xs ghost     [chevron-up]      aria-label "Previous match"
        ├── Button icon-xs ghost     [chevron-down]    aria-label "Next match"
        └── Button icon-xs ghost     [X]               aria-label "Close find"
```

`--thread-details-panel-width` is `17.5rem` = **280px**.

`THREAD_FIND_BAR_RESERVED_HEIGHT` is `36 + THREAD_DETAILS_CARD_GAP` = **48px**.
The chat view reserves that much so the bar never covers the first row
(`panel-chat-view.md` cites the same constant).

`inset="pill"` makes every button inside the addon `rounded-full`. The
`InputGroup` is `rounded-[var(--control-radius)]` = 8px, 1px `border-input` on
`bg-background` (dark: `input/32`) with `shadow-xs/5`, and takes a 3px inset
`ring` when the input has focus.

The input is `maxLength` **200**, `spellCheck=false`, `autoComplete="off"`,
placeholder and `aria-label` both **"Find in thread"**.

Right-click inside the bar has `stopPropagation`, so the chat's own context menu
does not open over it.

## The counter label

One 12px tabular slot, at least 40px wide, centred:

| Condition | Label | Colour |
| --- | --- | --- |
| empty query | `""` | — |
| counting (`complete === false`) | **"1/…"** | muted |
| a query with matches | **"{index+1}/{total}"** | muted |
| a query, settled, zero matches | **"0/0"** | `text-destructive` |
| status `loading` | **"Searching…"** | muted |
| status `error` | **"Search failed"** | muted |

`formatThreadFindCount` returns `"0/0"` for a total of zero and clamps the index
into range otherwise, so the label never reads `0/5` or `6/5`.

"1/…" is a literal `1` with an ellipsis character: while the server is still
counting, the first match is already selectable but the total is not known.

Navigation is disabled when the match count is zero, while loading, or while
counting. Close is never disabled.

## The live region

A separate `sr-only` `aria-live="polite"` span, driven by
`nextThreadFindAnnouncement`, which speaks **the settled outcome of each user
search or step, once**:

- an unsettled label is not announced; the first one yields an empty text
- a new `navigationId` always announces
- a settled, non-provisional announcement for the same navigation is kept, so a
  background refresh during streaming stays silent
- a provisional one ("Searching…", "Search failed") may be replaced by the count
  for the same navigation, so a new query passes through "Searching…" and its
  count is then spoken even when it equals the last one

`settled` is true on an error, or when there is no status, nothing is counting,
and the showing results belong to the current navigation.

## Opening, focus and closing

`mod+f` is `chat.find`, with `when: "!terminalFocus && !previewFocus"` — so a
focused terminal or preview takes `mod+f` for itself (`preview.find`).

`openThreadFind(threadKey)`:

- bumps `focusRequestId`, which the bar watches to **focus and select** the
  input, so a second `mod+f` on an open bar reselects the query rather than
  appending to it
- with a non-empty query it also restarts the search from the **viewport**
  (`readPosition(query)` through the attached timeline) and bumps
  `navigationId` and `requestId`
- on a thread that was not the open one it calls the timeline's `navigate()`,
  because opening find is manual navigation and must release live follow

`openThreadFindOnQuery(threadKey, {query, start?})` is the palette's door in: it
sets the query and a starting entry, so a message search result opens find at
that message. The thread's view shows it once it is on screen.

Close is `closeThreadFind()`, which resets the whole store to
`CLOSED_THREAD_FIND`. The bar's own `onClose` also runs the chat view's
`onClose`, which is what restores focus to the composer.

**Find is open in at most one thread**, named by `threadKey` in the store.
`retainThreadFindForRoute` is called from the `_chat` layout on every enter and
stay: a route showing anything else closes find, except that

- a modal page (Settings, Usage) draws over the thread and keeps it, and
- a side chat is shown by its parent's route, so the right panel's host ref
  counts as the shown key too.

## Keyboard

| Key | Effect |
| --- | --- |
| `mod+f` | open, or refocus and reselect, and re-anchor the search to the viewport |
| `Enter` | next match |
| `Shift+Enter` | previous match |
| `Escape` | the chat view's own handler closes find |

`Enter` and `Shift+Enter` both `preventDefault` **and** `stopPropagation`, so
neither reaches the composer. A key event during IME composition
(`isComposing`, or `keyCode === 229`) is ignored outright, so committing a
Japanese or Chinese candidate does not step the match.

## Highlighting

Matches are painted with the **CSS Custom Highlight API**, not by wrapping text
in elements. The comment gives the reason: paint find results without changing
rendered markdown or copied text. Two registered highlights:

| Name | Light | Dark |
| --- | --- | --- |
| `t3-thread-find` | text `oklch(0.216164 0.028283 77.423)` on `oklch(0.915 0.11 85)` | text `oklch(0.970151 0 0)` on `oklch(0.55 0.1 85)` |
| `t3-thread-find-active` | text `oklch(0.216164 0.028283 77.423)` on `oklch(0.774202 0.151946 74.331)` | same |

Each colour is overridable by an `--app-theme-search-match-*` custom property,
so a theme can restyle find without touching the code.

Where `CSS.highlights` or `Highlight` is missing, the hook paints nothing and
reports a null active range, so find still counts and scrolls but shows no
colour. A GPUI port has no such API and must emulate the behaviour below rather
than the mechanism.

Rules the painter enforces, all of which a port has to reproduce:

- **Only matches within one viewport height above and below are painted**; the
  active one always is. Blink rebuilds every registered highlight range on any
  DOM or style change, so painting a long transcript's every match is what the
  zone exists to avoid.
- `[data-thread-find-text]` marks searchable text; `[data-thread-find-ignore]`
  is skipped.
- A match inside a collapsed fold (`[hidden]`, `[data-thread-find-fold]`) is not
  painted, and selecting it **reveals the fold** first.
- Matches are grouped into text runs per layout box, and a run inside a
  multi-column box is marked unordered, because its rects do not increase down
  the page; ordered runs use a binary search over rects and unordered ones are
  scanned.
- A `MutationObserver` repaints on changes that touch searchable text or the
  watched attributes (`data-wrap`, `data-thread-find-fold`,
  `data-timeline-row-id`, `data-thread-find-text`, `data-thread-find-ignore`),
  keeping whichever match is selected.

## Scrolling to a match

`FIND_MATCH_VIEW_MARGIN` is **96px**.

- The row is reached through the virtual list's `scrollToIndex` with
  `animated: false` and `viewOffset: 96`. A pending jump is retargeted when
  activity inserts rows during layout.
- The margin is then clamped to
  `min(96, max(0, (viewportHeight - contentInsetEndAdjustment - matchHeight) / 2))`,
  so a tall match still lands inside the window, and the end inset (the
  composer) is kept clear.
- The container is scrolled only by the shortfall: above the top margin or below
  the bottom one, never when the match is already inside.
- Horizontal viewports are handled separately, walking **outwards** through
  every `pre` and markdown-table scroll area around the match and scrolling each
  by the overflow plus 16px, so a match inside a wide code block or table is
  brought into view sideways as well as down.
- A measurement is deferred when the DOM text precedes settled row sizes, so an
  offscreen match is not measured against a stale height.

## Search, counting, and local stepping

The query is trimmed and debounced **100 ms** before a request goes out; a
request is only issued once the debounced value equals the normalized one.

`progressive` picks the streaming atom (`searchThreadStream`) over the
single-shot one, which is what produces `complete === false` and the "1/…"
label.

Stepping is **local first**. When the showing result's `navigation` table already
covers the next index, nothing is sent: the store writes a `localSelection` with
the new index and match and bumps `navigationId`. That is what makes Enter feel
instant on a long thread. A local step is refused when a request is in flight,
when a refresh timer is pending, when the thread content has changed since, or
when the selection cannot be rebased onto the showing result — then it sends a
new search with `start` at the current match and `offset` at the delta.

`localSelection` is also dropped whenever the rendered theme changes, because the
server's match offsets depend on `theme` (it searches the rendered text).

Streaming keeps results fresh without restarting scans:

- a content change starts a **300 ms** debounce, then refreshes
- while a progressive search is pending the refresh is coalesced and re-run once
  that search settles
- a refresh prefers re-anchoring `start` to the showing match over a plain
  re-fetch, so the selection survives

`navigation` carries at most **17** entries by contract, so a port cannot assume
the whole thread's match map is present.

## Data

- `orchestration.searchThread` / `orchestration.searchThreadStream`
  (`orchestrationEnvironment.threadFind` / `threadFindProgressive`)
- input: `threadId`, `query` (trimmed, max 200), `theme` (`dark` | `light`),
  `skills[]` (`{name, displayName?}`, max 1000), `start?.{entryId, occurrence}`,
  `offset?`, `index?`
- output: `totalMatches`, `activeIndex`, `match.{entryId, runId, occurrence}`,
  `navigation[].{entryId, runId, startIndex, count}` (≤17), `snapshotSequence`,
  `complete?`
- error: `OrchestrationV2SearchThreadError`, message
  **"Could not search this thread. Please retry."**
- the thread projection, read inside the provider so a streamed delta
  re-renders only find
- store (zustand, in memory, not persisted): `threadKey`, `query`, `offset`,
  `start`, `focusRequestId`, `navigationId`, `requestId`, `localSelection`

Timeline fields handed down: `findOpen`, `findExpanded` (open with a non-blank
query), `findQuery` (empty until a match exists, so nothing highlights before
the first result), `activeFindMatch`, `findNavigationId`.

## Checklist

1. The bar floats 12px from the top-right of the canvas at
   `min(280px, 100% - 24px)` wide, and fades in rather than appearing abruptly.
2. The chat view reserves 48px so the bar never covers the first timeline row.
3. The counter sits in a fixed slot at least 40px wide with tabular figures, so
   stepping from 9/120 to 10/120 does not shift the buttons.
4. "0/0" is the only destructive-coloured label; "Searching…" and "Search
   failed" stay muted.
5. While the server is still counting the label reads "1/…" and both arrows are
   disabled.
6. `mod+f` on an already-open bar reselects the whole query instead of appending
   to it.
7. Enter steps forward, Shift+Enter back, and neither reaches the composer.
8. Committing an IME candidate with Enter does not step the match.
9. Stepping with a cached navigation table does not fire a request, and the jump
   is immediate.
10. The active match is a different, stronger colour than the others, and only
    one is active.
11. A match inside a collapsed fold is not painted until it is selected, which
    opens the fold.
12. A match inside a wide code block is scrolled into view horizontally as well
    as vertically, with 16px of slack.
13. Highlighting changes neither the rendered markdown nor what a copy puts on
    the clipboard.
14. Switching theme re-searches rather than reusing the old offsets.
15. Opening Settings over a thread keeps find open; navigating to another thread
    closes it.
