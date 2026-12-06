# panel-chat-markdown — rendered message content

Read `_TOKENS.md` first. Note the correction below on `--chat-content-max-width`.

## Files read

- `apps/web/src/components/ChatMarkdown.tsx` (2273) — the renderer and its component map
- `apps/web/src/components/chat/MarkdownCodeBlock.tsx` (374)
- `apps/web/src/components/chat/MarkdownCodeBlock.logic.ts` — fence language, cache keys
- `apps/web/src/components/chat/MarkdownTable.tsx` (121)
- `apps/web/src/components/chat/MarkdownDetails.tsx` (107)
- `apps/web/src/components/chat/MarkdownExternalLink.tsx` (117)
- `apps/web/src/components/chat/MarkdownFileLink.tsx` (485)
- `apps/web/src/components/chat/MarkdownThreadLink.tsx` (141)
- `apps/web/src/components/chat/MarkdownMermaidCodeBlock.tsx` (84)
- `apps/web/src/index.css:1921-2412` — the whole `.chat-markdown` stylesheet
- `apps/web/src/index.css:1834-1845`, `1567-1600` — code-block size and theme overrides

## Route path

None. Mounted by every timeline row that shows message text, and by the composer
preview (which shares most rules under `.composer-tiptap`).

## Correction to `_TOKENS.md`

`--chat-content-max-width` is **46rem = 736px only at the default chat width**. The
setting overrides it on `:root`:

| `data-chat-width` | `--chat-content-max-width` |
| --- | --- |
| (default, "comfortable") | `46rem` = 736px |
| `wide` | `72rem` = 1152px |
| `full` | `100%` |

`--html-preview-max-width` defaults to the same value and has its own
`data-html-preview-width` overrides (`72rem`, `100%`). A port must read the setting, not
hard-code 736px; `ChatCanvas`'s width probe measures the resolved value.

## Root element

```
<div class="chat-markdown w-full min-w-0 [overflow-wrap:anywhere] [word-break:break-word]
            text-sm leading-relaxed
            text-foreground/[calc(90%+var(--appearance-contrast-boost)/10)]"
     data-streaming (while streaming and not a remount of the same text)
     onCopy=handleCopy>
```

`inline` renders a `<span>` and drops the `text-sm leading-relaxed text-foreground/…`
part, so inline markdown inherits its sentence's size and colour. Body text is 14px /
`leading-relaxed` (1.625 → 22.75px) at **90% foreground opacity**, raised by one tenth
of `--appearance-contrast-boost`.

### Streaming

While streaming a non-inline message with no extensions and no task-list handler, the
text is split with `splitMarkdownBlocks` and each block is rendered by its own
`MarkdownSource`. Every block but the last is cached, so a streamed token re-parses only
the final block. `shownStreamingIds` is a module `Set`: it records that a reply was
already shown so a remount after a thread switch or a virtualized scroll does not
replay the streaming animation.

## Block styles (from index.css)

| element | rules |
| --- | --- |
| first / last child | `margin-top: 0` / `margin-bottom: 0` |
| `p`, `ul`, `ol`, `blockquote`, `pre`, table container | `margin: 0.65rem 0` (10.4px) |
| `h1`–`h6` | `margin: 1.25rem 0 0.5rem` (20px / 8px), `font-weight: 600`, `line-height: 1.3`, `color: var(--contrast-foreground)` |
| `h1` | `1.25rem` = 20px |
| `h2` | `1.125rem` = 18px |
| `h3` | `1rem` = 16px |
| `h4`, `h5`, `h6` | `0.875rem` = 14px |
| `h6` | colour `var(--contrast-muted-foreground)` |
| `ul` | `--list-gutter: 1.25rem`, `padding-inline-start: 1.25rem` (20px), `list-style-type: disc` |
| `ol` | `--list-gutter: max(1.25rem, var(--list-marker-sans, 0px))`, padding from that, `decimal`, markers `tabular-nums` |
| `ul ul` | `circle`; `ul ul ul` | `square` |
| `ol ol` | `lower-alpha`; `ol ol ol` | `lower-roman` |
| `.user-message-markdown ol` | forced back to `decimal` |
| `li + li` | `margin-top: 0.25rem` (4px) |
| `li.task-list-item` | `list-style-type: none` |
| task checkbox | `margin-block: 0 0.15em`, `margin-inline: calc(-1 * var(--list-gutter)) 0.35em`, `vertical-align: middle` — it sits **in** the gutter, replacing the marker |
| `blockquote` | `border-inline-start: 2px solid color-mix(in srgb, currentcolor 35%, transparent)`, `padding-inline-start: 0.8rem` (12.8px), `color: inherit` |
| `hr` | dark only: `border-color: var(--contrast-muted-foreground)` (surface borders vanish in dark bubbles) |
| `img` | `display: inline-block` — markdown assumes inline images; the Tailwind preflight's block `img` would stack them |
| `a` | `text-decoration: none` |
| `strong` | `font-weight: 700` |
| `section[data-footnotes]` | `margin-top: 1.25rem`, `border-top: 1px solid var(--contrast-border)`, `padding-top: 0.75rem`, `color: var(--contrast-muted-foreground)`, `font-size: 0.75rem` (12px); its `ol` has `margin: 0`; `li + li` 0.35rem |
| `a[data-footnote-ref]`, `a[data-footnote-backref]` | `inline-flex min-width:1rem` centred, `border-radius: 0.25rem`, `font-size: 0.6875rem` (11px), `font-weight: 600` |

**Inline code** (`:not(pre) > code`): `1px solid transparent` border,
`border-radius: 0.25rem` (4px), `box-decoration-break: clone`,
`background: color-mix(in srgb, var(--contrast-foreground) 10%, transparent)`,
`padding: 0.1em 0.35em`, `color: var(--contrast-foreground)`,
`font-size: 0.85em` — **relative to its sentence**, so it never towers over prose.
Inside a user bubble it swaps to `--contrast-message-foreground` at the same 10% mix.

**Bare `pre`** (no code-block frame): `max-width: 100%`, `overflow-x: auto`,
`1px solid var(--contrast-border)`, `border-radius: 0.5rem` (8px),
`background: var(--muted)`, `padding: 0.8rem 0.9rem` (12.8 / 14.4px), thin scrollbar
coloured `color-mix(in srgb, var(--contrast-border) 78%, transparent)` on transparent,
`::-webkit-scrollbar` height `var(--app-scrollbar-width)` (6px) with a fully rounded
thumb. `pre code` drops the inline-code border, background and padding.

### Ordered-list gutter

`orderedListGutterStyle` walks the list's `li` `value`s from `start`, tracks the widest
marker and, when it exceeds one digit, writes `--list-gutter: {width + 2}ch` inline.
The CSS resets `--list-gutter` on both `ul` and `ol` so a nested list does **not**
inherit a widened gutter. A multi-digit ordered list therefore indents further, and a
task list nested under it keeps the default 20px.

### Links

- Plain links: `color: var(--info-foreground)`, no underline. On hover **or**
  focus-visible they get a dotted underline drawn as a repeating radial gradient:
  `radial-gradient(circle, currentcolor 0.75px, transparent 1px)`, positioned
  `left bottom`, `repeat-x`, `background-size: 4px 2px`. File links, context chips and
  image links are excluded.
- **File links** (`.chat-markdown-file-link`): `display: inline-block`,
  `user-select: text`, `overflow-x: clip`, `text-overflow: ellipsis`,
  `white-space: nowrap`. Their icon is `display: inline`,
  `margin-inline-end: 0.2em`, `vertical-align: -0.125em`. Under Firefox
  (`@supports (-moz-appearance: none)`) the icon gets `pointer-events: none;
  user-select: none` so a drag resolves to the label, not the shared sprite symbol.
  They own their colour and focus ring.
- **External links**: a 14px favicon
  (`inline-block size-[14px] [vertical-align:-0.125em]`), wrapped in a
  `ms-[0.25em] me-[0.2em]` aria-hidden span, falling back to `GlobeIcon`; a loaded
  favicon image adds `rounded-sm`. The favicon and the link's **leading** run of text
  share a `whitespace-nowrap` span so the icon never ends a line alone; the rest is
  split per word, and any word longer than 16 characters is wrapped in
  `[overflow-wrap:anywhere]` — short labels such as PR numbers stay intact in narrow
  table columns.
- **Thread links**: title is the known title, else `Thread on {label}`, else the link's
  own label, else `Thread`. `aria-label` is `Thread, {title}`; tooltip is
  `Read the thread on {label}`.
- `markdownUrlTransform` only allows `http`, `https`, `irc`, `ircs`, `mailto`, `xmpp`
  (`SAFE_PROTOCOL`); anything else is dropped. Windows drive paths (`^[A-Za-z]:[\\/]`)
  are detected separately and routed to the file-link path.

### GitHub alerts

A blockquote carrying `data-alert` renders as `<div role="note"
data-markdown-alert={kind} class="my-1 border-s-2 ps-3 {border}">` with a title
paragraph `flex items-center gap-1.5 font-medium {title}` holding a `size-3.5` (14px)
icon, and the children below. The title paragraph is marked
`data-thread-find-ignore="true"` and `data-markdown-alert-label`.

| kind | label | icon | border | title colour |
| --- | --- | --- | --- | --- |
| `insight` | `Insight` | Star | `border-info` | `text-info` |
| `note` | `Note` | Info | `border-blue-500/70` | `text-blue-600` / dark `text-blue-400` |
| `tip` | `Tip` | Lightbulb | `border-emerald-500/70` | `text-emerald-600` / dark `text-emerald-400` |
| `important` | `Important` | MessageSquareWarning | `border-purple-500/70` | `text-purple-600` / dark `text-purple-400` |
| `warning` | `Warning` | TriangleAlert | `border-amber-500/70` | `text-amber-600` / dark `text-amber-500` |
| `caution` | `Caution` | OctagonAlert | `border-red-500/70` | `text-red-600` / dark `text-red-400` |

An unknown `data-alert` falls through to a plain blockquote.

### Headings and `aria-level`

`markdownHeadingRenderer(level)` renders the real tag but sets
`aria-level={min(level + headingLevelOffset, 6)}` when the context supplies an offset,
so a message's `h1` does not claim the page's heading level.

### Task lists

A `li` whose class contains `task-list-item` carries
`data-list-item-offset={node.position.start.offset}`. The checkbox resolves its source
marker **by offset** (`taskListMarkerOffset(text, listItemStart)`) rather than by index,
so streaming tokens do not re-render every list item. Without an `onTaskListChange`
handler the checkbox is rendered `readOnly`. With one it is a live checkbox named
`markdown-task` with `aria-label` `Toggle task`.

### Tables

```
div .chat-markdown-table-container          margin: 0.65rem 0
└ ScrollArea radius="none" chainVerticalScroll scrollFade  w-full max-w-full
│ └ table
└ div  mt-0.5 (2px) -mx-1 (−4px) flex items-center justify-end select-none
  └ Menu > Button variant="ghost-muted" size="icon-xs"  aria-label = copy label
       icon: CopyIcon size-3 (12px), CheckIcon while copied (1200ms)
    └ MenuPopup align="end"
       Copy as Markdown / Copy as CSV / Copy as HTML / Copy for chat apps
       / Copy as PNG (only when ClipboardItem and navigator.clipboard.write exist —
         an insecure origin such as plain http over a LAN has no image clipboard)
```

Cells: `padding: 0.45rem 0.75rem` (7.2 / 12px), `text-wrap: pretty`,
`text-align: start`, `vertical-align: top` — top-aligned so wrapped rows share a first
line. The first cell drops its start padding and the last drops its end padding, so the
outer columns sit flush with the surrounding prose. `thead th` adds
`border-bottom: 1px solid color-mix(in srgb, var(--contrast-border) 60%, transparent)`,
`padding-block: 0.55rem` (8.8px) and `font-weight: 600`; `tbody td` gets the same
bottom border. Every cell is capped at `max-width: 24rem` (384px) with
`overflow-wrap: break-word`, **except** a cell containing `[data-markdown-math]`, which
keeps its natural width and scrolls with the table. The horizontal scrollbar is forced
to `opacity: 1` in a table container, with thumb
`color-mix(in srgb, var(--muted-foreground) 60%, transparent)` (80% on hover), so
overflow stays discoverable when the edge fade falls between columns.

Math: `[data-markdown-math]` is `font-weight: normal; font-style: normal` and its `svg`
is `font-size: 1.21em`.

### Code blocks

`MarkdownCodeBlockFrame`:

```
div .chat-markdown-codeblock  dir="ltr"
  my-[0.65rem] text-start overflow-hidden rounded-lg (8px)
  border border-border/70 bg-secondary leading-snug
  dark: border-transparent, bg-input/32
  data-language={language}  data-wrap={"true"|"false"}
├ div .chat-markdown-codeblock-header
│   flex items-center justify-between gap-2
│   pt-1.5 (6px) pr-1.5 (6px) pb-0 pl-3 (12px) select-none
│   colour: color-mix(in srgb, var(--contrast-foreground) 72%, transparent)
│   data-thread-find-ignore
│ ├ title: span inline-flex min-w-0 items-center gap-1.5 font-mono text-2xs (11px/16)
│ │    with a fence title → PierreEntryIcon size-3.5 + the title, truncated
│ │    without one → the language name, truncated; or, when the language has a
│ │      specific icon, just the icon in a `inline-flex shrink-0 rounded-sm` span
│ │      with aria-label "Language: {language}" and the language as its tooltip
│ └ actions: span role="toolbar" aria-label="Code block actions"
│      flex items-center gap-0.5 (2px)
│    ├ [canWrap] wrap toggle — icon-xs, WrapTextIcon size-3, aria-pressed={wrapped},
│    │    variant "secondary" when wrapped else "ghost-muted"
│    ├ [canRun] run button — icon-xs ghost-muted, PlayIcon size-3
│    ├ viewToggle (mermaid: code ↔ diagram)
│    └ copy button — icon-xs ghost-muted, CopyIcon size-3 / CheckIcon while copied
└ children (the highlighted lines)
```

Inside the frame, `pre` has `margin: 0`. Code-block font size follows the user's code
size preference, scoped to `.chat-markdown .chat-markdown-shiki :is(.shiki, .diffs)`,
`.chat-markdown .chat-markdown-codeblock pre` and
`:is(.chat-markdown, .composer-tiptap) pre code`; inline code stays `em`-relative.
A custom theme (`html[data-theme-id]`) overrides the block's background, border and
header colour, and inline code's background, separately.

`canRun` is deliberately narrow: a run handler exists, the block is not streaming, the
language matches `^(?:sh|bash|zsh|fish|shell|powershell|pwsh)$`, the code ends in a
newline, the trimmed command is non-empty, it does not end in `\`, and the code
contains no `\p{Cc}` or `\p{Cf}` characters — control and invisible format characters
(bidi overrides, zero-width) would make the rendered command differ from what the
terminal receives. Copy strips a single trailing newline.

Wrap state is the `wordWrap` setting with a per-block override.

A **diagram** block skips the frame entirely:
`div my-[0.65rem] border border-transparent` with a right-aligned
`flex items-center justify-end gap-0.5 pt-1.5 pr-1.5 select-none` action row
(view toggle + copy) above the rendered diagram.

Highlighting is cached in an LRU of 500 entries / 50 MB keyed by code + language +
theme. Once lines are mounted individually (streaming), that renderer is kept after
streaming ends so switching to cached HTML cannot clear a live selection.

### Details / disclosure

`div my-2 (8px) border-y border-border/60`; the trigger is
`flex w-full cursor-pointer items-center gap-2 py-2 text-start text-sm font-medium
text-foreground`, its chevron `size-4 shrink-0 text-muted-foreground
transition-transform` (rotated 180° in RTL, 90° when open in the panel variant); the
body is `pb-3 ps-6 text-foreground/[calc(90%+var(--appearance-contrast-boost)/10)]`.

### Artifact template card

A `div` whose hast properties carry an artifact template renders
`CodexArtifactTemplateCard` instead of a `div`, with an icon chosen by
`ARTIFACT_TEMPLATE_ICON_BY_KIND` and a "use this template" action
(`onUseArtifactTemplate`).

### User-message specifics

`.chat-markdown.user-message-markdown [data-leading-whitespace]` is
`white-space: pre-wrap; user-select: none` — it restores the spaces a user typed at the
start of a line, which Markdown would drop; `pre-wrap` rather than `pre` so an indent
wider than the bubble wraps instead of pushing text out of view, and unselectable so a
copy carries the text as it was.

## Visible strings (verbatim)

| string | where |
| --- | --- |
| `Insight`, `Note`, `Tip`, `Important`, `Warning`, `Caution` | alert titles |
| `Toggle task` | task checkbox aria-label |
| `Language: {language}` | code-block icon aria-label |
| `Code block actions` | the action toolbar's aria-label |
| `Wrap lines` / `Disable line wrap` | wrap toggle label and tooltip |
| `Run in terminal` | run button label and tooltip |
| `Copy code` / `Copied` | copy button label and tooltip |
| `Copy table` / `Copied` | table copy button label and tooltip |
| `Copy as Markdown`, `Copy as CSV`, `Copy as HTML`, `Copy for chat apps`, `Copy as PNG` | the table copy menu |
| `Thread on {label}` | thread-link fallback title |
| `Thread` | thread-link last-resort title |
| `Thread, {title}` | thread-link aria-label |
| `Read the thread on {label}` | thread-link tooltip |

## States

| state | rendering |
| --- | --- |
| streaming | `data-streaming` on the root; only the last block re-parses; a remount of the same text does not re-mark it streaming |
| copied | the copy icon swaps to a check for 1200 ms |
| wrapped / unwrapped | `data-wrap` on the frame; the toggle becomes `secondary` variant with `aria-pressed=true` |
| runnable shell fence | an extra play button appears, only under the narrow `canRun` rule |
| no PNG clipboard | the `Copy as PNG` item is absent |
| find active | `.chat-markdown-codeblock-header`, the alert label and similar chrome carry `data-thread-find-ignore` so find does not match them |
| math cell | the 24rem cell cap is lifted |
| user bubble | inline code recolours to `--contrast-message-foreground`; ordered lists stay decimal; leading whitespace is preserved and unselectable |
| inline mode | a `<span>` with no size, line-height or colour of its own |

Copy handling: `onCopy` on the root rewrites the clipboard payload (see
`markdown-clipboard.ts`) so copied text matches the source markdown rather than the
rendered DOM. Table copies serialize to Markdown, CSV, HTML (with a
`<meta charset="utf-8">` prefix and `requireHtml`), a chat-app flavour (text + HTML) or
a PNG rendered lazily by `./tablePng`.

## Data

The markdown renderer itself calls no RPC. Its context supplies handlers that do:

| handler | leads to |
| --- | --- |
| `onTaskListChange` | a thread message edit through `dispatchCommand` |
| `onRunShellCommand` | opens a terminal and runs the command |
| `onUseArtifactTemplate` | inserts the template into the composer |
| `openMarkdownMedia`, `openDeferredMarkdownLink`, `startDeferredLinkOpen` | the right panel / preview surfaces |
| `openChangeRequestLink`, `openIssueLink`, `resolveThreadPullRequest`, `updateThreadPullRequestLink` | pull-request and issue reads |
| file links | workspace asset reads (`AssetWorkspaceAssetNotFoundError` is the miss case) |
| thread links | `getThreadLinkMetadata` |

`markdownServerConfigFieldsAtom` is an `Atom.family` per environment, memoized with
`markdownServerConfigFieldsEqual`, so a server-config change that does not touch the
markdown-relevant fields does not re-render any message. Settings read: `wordWrap`,
the code size preference, `data-chat-width`, `--appearance-contrast-boost`, math
enablement, and the editor list for file links.

Finished blocks' file-link sources are cached in
`finishedBlockFileLinkSources` with a 2,000,000-character cap
(`MAX_CACHED_BLOCK_CHARS`).

## Checklist for a screenshot reviewer

1. Body text is 14px at `leading-relaxed` and **90%** foreground opacity, not full
   opacity.
2. Block gaps are 10.4px (`0.65rem`), and the first and last blocks have none.
3. Heading sizes are 20 / 18 / 16 / 14 / 14 / 14 px at weight 600 with 20px above and
   8px below; `h6` is muted.
4. List indent is 20px; a list numbered past 9 indents further, and a nested list under
   it returns to 20px.
5. Nested bullets go disc → circle → square; nested ordered lists go decimal →
   lower-alpha → lower-roman, **except** in a user bubble, where they stay decimal.
6. A task-list checkbox replaces the bullet and sits in the gutter, vertically centred.
7. Inline code is 0.85em of its sentence with a 4px radius and a 10% foreground tint —
   it must not look like a code block.
8. A bare `pre` has an 8px radius, a `--contrast-border` hairline and a `--muted` fill;
   a fenced block instead has the header frame with `bg-secondary` (dark: `input/32`,
   transparent border).
9. The code-block header is 11px monospace at 72% foreground, 6px above, 12px from the
   left, with 12px action icons on the right and no bottom padding.
10. Wrapping toggles to a `secondary` button; the run button appears only for shell
    fences that end in a newline.
11. Links are `--info-foreground` with no underline until hover or keyboard focus, when
    a 4px-pitch dotted underline appears.
12. An external link shows a 14px favicon that never ends a line by itself.
13. An alert renders as a 2px start border with a coloured 14px icon and bold label;
    check all six colours.
14. A blockquote's border is 2px at 35% of the current text colour, 12.8px from the text.
15. Table cells are top-aligned, 7.2×12px padded, with the outer columns flush to the
    prose edges, and a 1px 60%-border rule under the head row and every body row.
16. A table's copy button sits at the right, 2px below the table, as a 12px icon.
17. A horizontal table scrollbar is always visible when the table overflows.
18. Footnotes sit under a 1px `--contrast-border` rule at 12px muted text.
19. Changing the chat-width setting to wide widens the lane to 1152px and to full
    removes the cap — the composer and the timeline must change together.
