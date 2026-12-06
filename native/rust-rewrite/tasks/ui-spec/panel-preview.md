# panel-preview — the browser preview surface

Mounted as a right-panel surface (`panel-right-tabs.md`, surface kind
`preview`), and also as the thread's own preview presentations. `PreviewPanel`
wraps `PreviewView` in `PreviewPanelShell`, which is specified in
`panel-right-tabs.md` (modes, width, collapse, focus return) and is **not**
repeated here. Tokens and primitives are in `TOKENS-B.md`.

## Original files read

| File | Lines | What it gives |
| --- | --- | --- |
| `apps/web/src/components/preview/PreviewPanel.tsx` | 63 | the gate and the shell |
| `apps/web/src/components/preview/PreviewView.tsx` | 1153 | the surface: chrome wiring, the two rendering paths, overlays, capture, annotation |
| `apps/web/src/components/preview/PreviewChromeRow.tsx` | 302 | the address bar and its buttons |
| `apps/web/src/components/preview/PreviewMoreMenu.tsx` | 209 | the overflow menu |
| `apps/web/src/components/preview/PreviewEmptyState.tsx` | 106 | the start page |
| `apps/web/src/components/preview/PreviewRecentUrlCard.tsx` | 53 | a recent row |
| `apps/web/src/components/preview/PreviewLocalServerCard.tsx` | 32 | a discovered-server row |
| `apps/web/src/components/preview/PreviewUnreachable.tsx` | 157 | the error pages |
| `apps/web/src/components/preview/PreviewFindBar.tsx` | 141 | find in page |
| `apps/web/src/components/preview/ZoomIndicator.tsx` | 48 | the zoom pill |
| `apps/web/src/components/preview/AgentBrowserCursor.tsx` | 94 | the agent's cursor |
| `apps/web/src/components/preview/previewConstants.ts` | 20 | the error-code messages and the recent limit |

Not laid out: `BrowserSurfaceSlot` and `ServerBrowserSurface` (the page itself
— a native web-contents view and a streamed-frame view), `BrowserDeviceToolbar`,
`PreviewAnnotationSpeech`, `ThreadPreviewMiniPlayer`, `BrowserMockup`. See
**Gaps**.

## Gate

With no preview-operate grant, or when preview is unavailable in this client,
the shell holds a centred column (`gap-3 p-8 text-center`) with one `max-w-sm
text-sm text-muted-foreground` sentence:

- grant held but unavailable: **"Preview is only available in the T3 Code
  desktop app."**
- no grant: **"Pair this client again with preview access to control browser
  previews."**

## Frame

`flex min-h-0 flex-1 flex-col bg-background`, carrying `data-preview-view` and
`data-thread-key`. Two children: the chrome row, then a
`relative min-h-0 flex-1 overflow-hidden` body.

## Chrome row (`PreviewChromeRow`)

A `form`, `flex h-10 min-h-10 shrink-0 items-center gap-1 border-b
border-border/60 bg-background px-2`, marked `data-surface-subheader`. Inside
an inline preview panel it becomes **28px** with `mb-3` and a transparent
bottom border — the same rule as the diff and file subheaders.

Left to right:

1. **Navigation group** — `flex items-center gap-0.5`, `role="group"`,
   `aria-label` **"Navigation"**; three `ghost icon-xs` buttons:
   - **Back** (`ArrowLeft`), disabled when there is no history behind.
   - **Forward** (`ArrowRight`), likewise.
   - **Refresh** / **Stop** — the spinning `RefreshIcon`; while loading the
     label and action are **"Stop"**, otherwise **"Refresh"**.
2. The caller's leading actions. `PreviewView` puts a **profile badge** there
   when the tab is not in the default browser profile: `Badge variant="outline"
   max-w-28 shrink-0` with the profile name truncated and the full name as its
   tooltip. A profile that no longer exists reads **"Removed profile"**.
3. **Address bar** — `InputGroup variant="ghost"`, 28px, `flex-1`, a group
   named `group/address`. Input `size="sm"`, placeholder and `aria-label`
   **"Search or enter URL"**, spellcheck off, the surface's
   `data-workspace-focus-default`, marked `data-preview-url-input`.
   - It shows the live URL when unfocused and the draft when focused. Focus
     copies the URL into the draft and selects it a microtask later.
   - **Enter** submits the trimmed draft (an empty one does nothing) and blurs.
     **Escape** restores the URL and blurs. During IME composition both are
     suppressed, and Enter is defaultPrevented so the form does not submit
     implicitly.
   - **Open in system browser** sits as an inline-end addon, a `ghost icon-xs`
     button with `ExternalLink`, `aria-label` and tooltip **"Open in system
     browser"**. It is invisible and non-interactive at rest and fades in on
     hover of the address group or focus within it; it is hidden entirely while
     the input is focused.
4. **Annotate** — `ghost icon-xs`, `secondary` while active, with
   `MousePointerClick` tinted `--primary` when active, `aria-pressed`.
   `aria-label` **"Annotate preview"** / **"Cancel annotation"**. Tooltip:
   **"Annotate elements, regions, and drawings"**, or **"Cancel annotation
   (Esc)"** while active, or the disabled reason — **"Page didn't load. Pick is
   unavailable until the page renders"** when the page is unreachable.
5. **Capture** — `ghost icon-xs`, `secondary` while recording, with `Camera`
   tinted `--destructive` when recording plus a 6px pulsing `--destructive` dot
   at `right-0.5 top-0.5`. `aria-label` **"Capture screenshot"** /
   **"Stop recording"**; tooltip **"Screenshot · Shift-click to record"** /
   **"Stop recording"**. A **Shift**-click records instead of shooting.
6. **Picture in picture** — `ghost icon-xs`, `secondary` while floating, with
   `PictureInPicture2` tinted `--primary`, `aria-pressed`, label **"Float
   preview over chat"** / **"Close floating preview"**.
7. The caller's trailing actions — `PreviewView` puts the more menu there.

**Loading progress bar**: a sibling of the form, `aria-hidden`, with
`data-loading`, `pointer-events-none absolute bottom-0 left-0 z-10 h-0.5 w-full
origin-left rounded-r-full bg-primary` and an inline
`box-shadow: 0 0 6px 1px var(--color-ring)`. The animation itself is the
`preview-loading-progress` class.

## More menu (`PreviewMoreMenu`)

Trigger: `ghost icon-xs` with `MoreVertical`, `aria-label` **"Preview menu"**,
tooltip **"More"**. Popup aligned `end`, offset 6. Items, in order:

| Item | Shown when | Note |
| --- | --- | --- |
| **Find on page** | the action exists | with the resolved `preview.find` shortcut as a `MenuShortcut` |
| **Hard reload** | always | |
| **Open DevTools** | the action exists | |
| **Open separate preview window** / **Close separate preview window** | the action exists | |
| the move item | a move target exists | label **"Open in the environment's browser"**, **Open in `<environment>`'s browser**, or **"Open on this computer"** |
| **Show device toolbar** / **Hide device toolbar** | always | pressed state is "the viewport is not `fill`" |
| submenu **Appearance** | always | radio group **System**, **Light**, **Dark** |
| separator | | |
| **Zoom** row | always | does not close on click, and its click is defaultPrevented |
| separator | | |
| **Profile: `<name>`** | a profile name exists | a group label, `max-w-64`, truncated |
| **Clear cookies** | always | never disabled |
| **Clear cache** | always | never disabled |

Everything above the profile group is disabled while the tab has no live
rendering (no runtime tab, or neither the server nor the desktop overlay owns
web contents).

The **Zoom** row is `justify-between`: the word **"Zoom"**, then an
`outline icon-xs` **Zoom out** (`Minus`), the percentage in `min-w-12
text-center text-xs tabular-nums text-muted-foreground`, an `outline icon-xs`
**Zoom in** (`PlusIcon`), and a `ghost icon-xs` **Reset zoom** (`RotateCcw`).

## Body

The body holds, by priority:

1. **Server-rendered tab** (frames streamed from the environment): when the
   viewport is not `fill` and the page is neither empty nor unreachable, the
   `BrowserDeviceToolbar` is pinned at `absolute inset-x-0 top-0 z-10`. Below
   it, an `absolute inset-x-0 bottom-0` box whose `top` is the toolbar height
   (0 when the viewport is `fill`) holds `ServerBrowserSurface` at `absolute
   inset-0 h-full w-full`. The box becomes `invisible` — not unmounted — while
   the empty state or the error page shows, because the surface must stay
   connected for a URL picked on the start page to reach the page.
2. **Desktop tab**: `BrowserSurfaceSlot` at `absolute inset-0 h-full w-full`,
   holding the page overlays. Without the preview bridge, a centred
   `p-8 text-center` sentence instead: **"This tab is open in the T3 Code
   desktop app."**
3. **Empty state** — below.
4. **Zoom indicator** — when there is a desktop overlay.
5. **Page overlays** — when no desktop slot is shown (the server path), the
   same overlays are rendered directly in the body.
6. **Error page** — a `absolute inset-0 z-10 bg-background` layer: the
   file-not-shown page when the failed load produced a download, else the
   unreachable page.

### Page overlays

- **Agent cursor** (`AgentBrowserCursor`) — shown while a desktop overlay
  exists, the page is loaded and nothing is recording on that tab.
  `pointer-events-none absolute left-0 top-0 z-40`, moving with a 150 ms
  `[opacity,transform]` transition (none under reduced motion). It is a 20px
  `MousePointer2` with `fill-background stroke-2 text-primary drop-shadow-sm`,
  nudged half a pixel up and left, over a 16px `--primary/25` ping ring at
  `left-0.5 top-0.5` (not animated under reduced motion). Positions are scaled
  by the layout zoom factor.
- **Find bar** — below.

### Zoom indicator

`pointer-events-none absolute top-3 right-3 z-20 select-none rounded-full
border border-border/70 bg-popover/95 px-2.5 py-1 text-xs font-medium
text-foreground shadow-md/10 backdrop-blur`, showing the zoom as a rounded
percentage. It appears on any zoom change beyond 0.001, transitions
`opacity` and `translate-y` over 200 ms `ease-out` (visible: full opacity, no
offset; hidden: transparent, 4px up), and hides itself after **1500 ms**. It
sets `aria-hidden` while hidden rather than unmounting.

### Find bar (`PreviewFindBar`)

`pointer-events-auto absolute top-3 right-3 z-40 w-[min(22rem,calc(100%-1.5rem))]`
holding an `InputGroup variant="popover" size="lg"` with `role="search"` and
`aria-label` **"Find in page"**.

- Input `type="search" size="sm"`, placeholder and `aria-label` **"Find in
  page"**, `maxLength` 200, spellcheck and autocomplete off. It focuses and
  selects on open, and again whenever the find shortcut fires (the request id
  bumps).
- Inline-end addon, `inset="pill"`: the counter `<active>/<matches>` in
  `min-w-10 text-center text-xs tabular-nums`, `aria-live="polite"`,
  `--muted-foreground` normally and `--destructive` when the query has zero
  matches; then three `ghost icon-xs` buttons — **"Previous match"**
  (`ChevronUpIcon`), **"Next match"** (`ChevronDownIcon`), both disabled
  without matches, and **"Close find"** (`XIcon`).
- Typing starts a new search session forward; emptying the query clears the
  result and stops the search. **Enter** steps forward, **Shift+Enter** back,
  **Escape** closes; all three stop propagation. IME composition is ignored.
- Chromium reports `-1` for a field an update leaves unchanged, so each field
  keeps its previous value in that case.
- Unmounting stops the in-page search.
- When the page cannot be searched, an info toast says **"Find on page isn't
  available for this page"**.

### Empty state (`PreviewEmptyState`)

With no discovered servers and no recents: an `Empty` with a `variant="icon"`
media holding an 18px `Globe` in `--muted-foreground`, the title **"No preview
yet"**, and the description **"Type a URL above, or run a dev script. Local
servers this thread starts will show up here automatically."**

Otherwise a scrolling column, `px-5 py-8`, with an inner `mx-auto w-full
max-w-xl flex-col gap-6`:

- **Recently used** (at most 8 entries with a parseable URL): a `gap-2 text-sm
  text-muted-foreground` heading row with a 16px `History` icon and an `h2
  font-medium`, then a `DiscoveryList` of recent rows.
- **Local servers**: the same heading shape with a 16px `RadioTower` icon and
  **"Local servers"**, a `DiscoveryList` of server rows, then a `px-1 text-xs
  text-muted-foreground` line: **"Select a live local server to open it in this
  browser tab."**

**Recent row** — `group relative flex w-full items-center`: a full-width button
(`gap-3 px-3 py-3 pr-10 text-left`, hover `bg-accent/40`, focus-visible 2px
inset `--ring`) holding the favicon, then a two-line column — the title (or the
`host + path + search + hash` label) in `truncate text-sm font-medium
text-foreground`, and under it `<label> · <relative visit time>` in
`truncate text-xs text-muted-foreground` (just the time when there is no
title). A remove button sits `absolute right-3`, `rounded p-1
text-muted-foreground` with a 14px `X`, `aria-label` **Remove `<label>` from
history**, invisible until the row is hovered or it is focus-visible.

**Server row** — a `DiscoveryListRow` whose icon is the favicon, whose title is
the process name (or **"Listening"** when there is none) and whose description
is `<host>:<port>`.

At most **10** URLs are kept in the per-thread history
(`PREVIEW_RECENT_URL_LIMIT`), of which 8 are shown.

### Error pages

Both share a layout: a scrolling `relative flex h-full min-h-0 w-full
bg-background` with an inner `mx-auto w-full max-w-xl flex-1 flex-col px-8
py-12 sm:py-16`, opening with a 48px line-drawing icon (a document with a
stroke through it, `viewBox 0 0 64 64`, 2.5px strokes) in
`--muted-foreground/70` and `mb-6`, then an `h1` at `text-2xl font-semibold
leading-tight` with `mb-3`, then a `text-sm leading-relaxed
text-muted-foreground` paragraph. Actions sit in an `mt-auto pt-8` row.

**Unreachable** — title **"This site can't be reached"**; body
**`<host>`: `<friendly error>`.** with the host in `font-semibold
text-foreground`. The friendly error comes from the code table:

| Code | Message |
| --- | --- |
| `ERR_NAME_NOT_RESOLVED`, `ERR_NAME_RESOLUTION_FAILED` | DNS address could not be found |
| `ERR_CONNECTION_REFUSED` | Connection refused |
| `ERR_SOCKS_CONNECTION_FAILED` | Could not reach this port on the environment |
| `ERR_CONNECTION_RESET` | Connection was reset |
| `ERR_CONNECTION_CLOSED` | Connection was closed |
| `ERR_CONNECTION_TIMED_OUT`, `ERR_TIMED_OUT` | Connection timed out |
| `ERR_INTERNET_DISCONNECTED` | No internet connection |
| `ERR_CERT_AUTHORITY_INVALID` | Certificate authority is not trusted |
| `ERR_CERT_COMMON_NAME_INVALID` | Certificate hostname mismatch |
| `ERR_CERT_DATE_INVALID` | Certificate is expired or not yet valid |
| `ERR_TOO_MANY_REDIRECTS` | Too many redirects |

Then the raw code in `mt-8 text-xs uppercase tracking-wide
text-muted-foreground/70` — the description, or `ERR_<|code|>`, or
`ERR_FAILED`.

Actions: an `sm outline` **"Details"** / **"Hide details"** toggle on the left,
then, pushed right, the move button (when a move target exists) and a primary
`sm` **"Reload"**.

Expanded details is an `mt-6 rounded-lg border border-border bg-muted/40 p-4
text-sm` block: **"Try:"** in `font-medium text-foreground`, then a disc list
in `--muted-foreground` — **"Checking your connection"**, **"Confirming the dev
server is running"**, **"Opening it in the environment's browser, which reaches
its network"** (only when a move target exists), **"Checking the proxy and the
firewall"**.

**File not shown** — title **"This file can't be shown here"**; body
**`<fileName>` from `<host>` was downloaded instead.** with the file name in
`font-semibold text-foreground`. Actions, right-aligned: an `sm outline`
**"Open in browser"** and, when there is a download URL, a primary `sm`
**"Download"** rendered as a download link.

## Interactions, toasts and reports

| Trigger | Result |
| --- | --- |
| submit an address that is not http(s) | error toast **"Could not open this address"** with **"Enter an http or https URL."** |
| submit fails otherwise | the same title with the thrown message, else **"An error occurred."** |
| open in system browser fails | **"Unable to open browser"** |
| a tab change fails | **"Unable to change the browser tab"** |
| moving the tab fails | **"Unable to move the browser tab"** |
| updating the popped-out preview fails | **"Unable to update popped-out preview"** |
| a screenshot or recording is saved | a toast titled **"Screenshot saved"** / **"Recording saved"** with an **"Attach to chat"** action and a **"Copy path"** action that becomes **"Copied!"** |
| attaching the capture fails | **"Unable to add to chat"**, with **"Open the chat this capture came from and try again."** or **"The chat isn't ready to accept input right now."** |
| copying the path fails | **"Unable to copy screenshot path"** / **"Unable to copy recording path"**, or **"Clipboard API unavailable."** |
| recording fails to start or stop | **"Unable to start recording"** / **"Unable to stop recording"** |
| a screenshot fails | **"Unable to capture screenshot"** |
| the picked element cannot be captured | **"Could not capture the picked element"** with **"The annotation was kept without the screenshot."** |

The thumb buttons (back/forward mouse buttons) are routed from the shell's
`onMouseDown`/`onMouseUp` into the preview action bus, and only while the
focused surface is a preview.

## Gaps

Not laid out, and each its own component tree a porting worker will meet
separately:

- `BrowserSurfaceSlot` / `ServerBrowserSurface` — the page itself. These are a
  native web-contents view and a streamed-frame canvas; neither has an HTML
  tree to port. What surrounds them is fully specified above.
- `BrowserDeviceToolbar` — the device-emulation strip (its presets, the width
  and height fields, the aspect-ratio lock). Only its position and its height
  constant are given here.
- `PreviewAnnotationSpeech` — the voice-annotation session UI.
- `ThreadPreviewMiniPlayer` — the floating picture-in-picture player, with its
  own gesture and layout logic (`previewMiniPlayerGesture.ts`,
  `previewMiniPlayerLayout.ts`).
- `BrowserMockup` — the decorative browser frame used elsewhere.

## Screenshot-review checklist

1. As a right-panel tab the chrome row is 28px with a transparent bottom border
   and 12px of space beneath; standalone it is 40px with a `--border/60` border.
2. Back, forward and refresh are 20px ghost icon buttons at `gap-0.5`, and
   refresh becomes a stop button with the spinner while loading.
3. The address field fills the row at 28px and shows the live URL, not the
   draft, when unfocused.
4. "Open in system browser" is invisible until the address group is hovered.
5. A non-default profile shows an outline badge, capped at 112px, left of the
   address field.
6. Annotate, capture and picture-in-picture switch to the `secondary` variant
   when active, with their icons tinted `--primary` (or `--destructive` while
   recording, with the pulsing dot).
7. The loading bar is a 2px `--primary` line along the row's bottom edge with a
   ring-coloured glow.
8. The zoom pill sits top-right, rounded-full on `--popover/95` with a blur, and
   fades out after 1.5 s.
9. The find bar sits top-right at 352px, or `100% − 24px` when narrower, and its
   counter turns `--destructive` at zero matches.
10. The empty state with nothing to show is the centred `Empty` with the globe
    medallion; with content it is a 576px column with two labelled sections.
11. A recent row reveals its remove button on hover only.
12. The unreachable page: 48px struck-through document icon, a 24px title, the
    host in bold, the raw code in small caps at the bottom, Details on the left
    and Reload on the right.
13. Expanding Details shows the bordered `--muted/40` list, with the
    environment-browser bullet only when a move target exists.
14. On the server path, switching to a device viewport inserts the toolbar at the
    top and the page shifts down by exactly the toolbar height.
15. With the empty state showing over a server tab, the page box is invisible but
    still mounted — picking a URL there navigates the same tab.
