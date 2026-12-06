# Shared scale and theme tokens (lane B)

Every lane-B spec (`settings*.md`, `issues.md`, `pull-requests.md`, `usage.md`,
`workflows.md`, `panel-*.md`) quotes pixels and token names resolved with this
table. Read it once; the per-screen specs do not repeat it.

Source read: `apps/web/src/index.css` (2758 lines, Tailwind v4 `@theme` blocks),
`apps/web/vite/tailwind.ts` (no JS config; the scale lives in CSS),
`apps/web/src/components/ui/{button,select,switch,sidebar}.tsx`.

Tool: `native/rust-rewrite/tools/tw_px_b.py` resolves a class list or a whole
`.tsx` file to these numbers. `python3 -I native/rust-rewrite/tools/tw_px_b.py
--class "flex h-12 items-center gap-3 border-b ps-5 pe-2"`. `--selftest` checks
the table below still holds.

## Base units

| Token | Value | Notes |
| --- | --- | --- |
| root font size | 16px | browser default, never overridden |
| `--spacing` | 0.25rem = **4px** | so `p-3` = 12px, `gap-1.5` = 6px, `size-3.5` = 14px |
| `--radius` | 0.5rem = **8px** | `--control-radius` is also 0.5rem = 8px |
| `--app-scrollbar-width` | 6px | |
| `--sidebar-content-inset` | 0.5rem = 8px | padding of `SidebarGroup` / `SidebarFooter` |
| `--sidebar-control-gap` | 0.5rem = 8px | gap inside a sidebar row |
| `--sidebar-row-content-inset` | 0.625rem = 10px | inline padding of a sidebar row |
| `--workspace-topbar-height` | 52px | `max(40px, titlebar-area-height)` on desktop |
| `--chat-content-max-width` | 46rem = 736px | |
| `--thread-details-panel-width` | 17.5rem = 280px | |
| `--glass-blur` | 12px light / 16px dark | `--glass-opacity` 80%, saturation 1.14 / 1.08 |

## Radii

`rounded-none` 0 · `rounded-sm` 4px · `rounded-md` 6px · `rounded-lg` 8px ·
`rounded-xl` 12px · `rounded-2xl` 16px · `rounded-3xl` 20px · `rounded-full` 9999px.

## Font sizes (size / line-height)

| Class | px |
| --- | --- |
| `text-5xs` | 7 / 7 |
| `text-4xs` | 8 / 8 |
| `text-3xs` | 10 / 14 |
| `text-2xs` | 11 / 16 |
| `text-xs` | 12 / 16 |
| `text-sm` | 14 / 20 |
| `text-base` | 16 / 24 |
| `text-lg` | 18 / 28 |
| `text-xl` | 20 / 28 |
| `text-2xl` | 24 / 32 |

`2xs`-`5xs` are app additions (`@theme inline` in index.css) for metadata rows,
badges, counters and keyboard hints.

Families: `--font-sans` = `-apple-system, BlinkMacSystemFont, "Inter Variable",
"Segoe UI", system-ui, sans-serif`. `--font-mono` = `ui-monospace, "SF Mono",
"SFMono-Regular", Menlo, Consolas, "Liberation Mono", monospace`.

## Container widths (`max-w-*`)

`xs` 320 · `sm` 384 · `md` 448 · `lg` 512 · `xl` 576 · `2xl` 672 · `3xl` 768 ·
`4xl` 896 · `5xl` 1024 · `6xl` 1152 · `7xl` 1280 (px).

## Breakpoints

`sm` 640 · `md` 768 · `lg` 1024 · `xl` 1280 · `2xl` 1536 (px). `max-sm:` means
below 640, `max-md:` below 768. Container queries appear as
`@min-[32rem]/settings-row:` = the row's own width ≥ 512px.

## Colour tokens

Utilities name a token, never a literal: `bg-card/40` is `--card` at 40% alpha,
`text-muted-foreground` is `--contrast-muted-foreground`. The `contrast-*`
indirection applies the Appearance page's contrast boost; port it as the plain
token unless a spec says otherwise.

Light (`:root`) / dark (`@variant dark`) values of the tokens lane B uses:

| Token | Light | Dark |
| --- | --- | --- |
| `--background` | `--color-zinc-25` = oklch(99.2% 0 0) | `#000` |
| `--foreground` | zinc-900 | neutral-100 |
| `--card` | white | neutral-950 mixed 97% with white |
| `--popover` | white | same as card |
| `--muted` | zinc-50 | white at 3% |
| `--muted-foreground` | zinc-500 | neutral-400 |
| `--accent` | zinc-100 | white at 4% |
| `--border` | zinc-200 | white at 8% |
| `--input` | zinc-300 | white at 11% |
| `--primary` | oklch(0.488 0.217 264) | oklch(0.571 0.21 264) |
| `--primary-foreground` | white | white |
| `--secondary` | zinc-50 | white at 3% |
| `--error` / `--error-foreground` | red-500 / red-700 | red-500+white / red-400 |
| `--warning` / `--warning-foreground` | amber-500 / amber-700 | amber-500 / amber-400 |
| `--success` / `--success-foreground` | emerald-500 / emerald-700 | emerald-500 / emerald-400 |
| `--info` / `--info-foreground` | blue-500 / blue-700 | blue-500 / blue-400 |
| `--destructive` | `--error` | `--error` |
| `--sidebar` | zinc-50 | `--card` |
| `--sidebar-foreground` | `--foreground` | `--foreground` |
| `--sidebar-muted-foreground` | `--muted-foreground` | `--muted-foreground` |
| `--sidebar-row-hover` | zinc-25 | `--accent` |
| `--sidebar-row-active` | white | `--accent` |
| `--sidebar-row-selected` | white | `--muted` |
| `--sidebar-border` | `--border` | `--border` |
| `--sidebar-icon-color` | `color-mix` of muted-foreground (see index.css:113) | same |
| `--warning-surface` | warning at 8% | warning at 16% |
| `--error-surface` | error at 8% | error at 16% |
| `--guest` / `--guest-foreground` | fuchsia-500 / fuchsia-600 | / fuchsia-300 |
| `--code-background` | card mixed 90% with background | same rule |

Shadows used by these screens: `shadow-xs` = `0 1px 2px rgb(0 0 0 / 5%)`,
`shadow-xs/5` is that at 5% alpha; `shadow-2xl/40` on the settings modal.

## Control primitives (pixels, desktop `sm:` values in brackets)

`Button` (`components/ui/button.tsx`) — radius `--control-radius` 8px, 1px
border, `font-medium`, `text-base` (`sm:text-sm`), gap 8px, icon 18px
(`sm:` 16px), `active` scale 0.97, disabled opacity 64%, focus ring 2px inset
`--ring` with a 1px `--background` offset.

| size | box |
| --- | --- |
| `default` | h 36 (32), px 11 |
| `lg` | h 40 (36), px 13 |
| `xl` | h 44 (40), px 15, text-lg (base) |
| `sm` | h 32 (28), px 9, gap 6 |
| `xs` | h 28 (24), px 7, text-sm (xs), icon 16 (14) |
| `compact` | h 28, px 7, radius 6, text-xs, icon 14 |
| `micro` | h 20, px 5, radius 4, text 11, icon 12 |
| `icon` | 36 (32) square |
| `icon-sm` | 32 (28) square |
| `icon-xs` | 28 (24) square, icon 16 (14) |
| `icon-micro` | 20 square, radius 4, icon 12 |
| `icon-tiny` | 16 square, icon 12 |
| `icon-lg` / `icon-xl` | 40 (36) / 44 (40) square |
| `multiline` | min-h 36 (32), px 11, py 5, wraps |

Variants (border / fill / text): `default` primary fill on `--primary` border
with white 16% inset highlight; `outline` `--input` border on `--popover`
(`dark:--input/32`), hover `--accent/50`; `ghost` transparent border, hover
`--accent`; `ghost-muted` same with `--muted-foreground` text going to
`--foreground` on hover; `secondary` `--secondary` fill; `destructive`
`--destructive` fill, white text; `destructive-outline` `--input` border,
`--destructive-foreground` text, hover `--destructive/4`; `warning-outline`
`--warning/32` border on `--warning-surface`; `link` underline on hover;
`glass` translucent, `rounded-full`.

`Switch` (`components/ui/switch.tsx`) — track h = thumb+2, w = thumb*2-2,
`rounded-full`, 2px padding. Default thumb `--spacing(5)` = 20px (`sm:` 16px) so
the track is 22x42 (18x30 on desktop); the small variant is thumb 16 (`sm:` 14)
→ track 18x30 (16x26). On: `--primary`; off: `--input`; thumb `--background`
(dark unchecked `--muted-foreground`); disabled opacity 64%; 150ms translate.

`Select` trigger (`components/ui/select.tsx`) — `rounded-lg` 8px, 1px
`--input` border on `--background` (`dark:--input/32`), `min-w-36` = 144px, gap
8, chevron 16px at 80% opacity. Sizes: `default` min-h 36 (32) px 11; `sm`
min-h 32 (28) px 9; `xs` h 28 (24) px 7 radius 6 text-sm (xs); `compact` h 28
px 7 radius 6 text-xs. Popup: `rounded-lg`, 4px padding, glass dropdown,
`max-h` = available height, scroll arrows 24px tall. Item: min-h 32 (28),
`rounded-sm` 4px, px 8, py 4, text-base (sm); highlighted `--accent` with
`--accent-foreground`; selected `--foreground` at 8%. Group label: px 8, py 6,
`text-xs`, `font-medium`, `--muted-foreground`. In a settings row the trigger is
widened to `min-w-40` = 160px.

`SidebarMenuButton` (`components/ui/sidebar.tsx`) — full width, gap 8px, radius
8px, inline padding 10px, `[&>svg]:size-4`, text `--sidebar-muted-foreground` at
80% and `font-medium`. `default` h 32 py 6 text-sm; `sm` h 28 py 8 text-xs; `lg`
h 48 py 8 text-sm; `icon` 32 square. Hover `--sidebar-row-hover` with
`--sidebar-foreground` text; active (pressed) `--sidebar-row-active`; selected
(`data-active`) `--sidebar-row-selected` + `font-medium`; disabled opacity 64%;
focus ring 2px inset `--ring`.

`SidebarGroup` padding 8px. `SidebarMenu` is a column with 4px gaps.
`SidebarFooter` column, gap 8, px 8, pt 4, pb 8.

`Kbd` renders a single key cap; used for the `/` hint in the settings search row.

## Dialog chrome (`components/ui/dialog.tsx`, `dialog-styles.ts`)

```
DialogBackdrop   fixed, z 50, class `dialog-backdrop`, 200ms opacity in/out
DialogViewport   fixed inset 0, z 50, grid-rows [1fr auto 1fr], padding 16,
                 popup in row 2 (vertically centred)
DialogPopup      class `dialog-glass`, radius 16 (`rounded-2xl`), 1px border,
                 width 100% of the viewport box, max-h 100%, max-w 512
                 (`max-w-lg`) unless the caller overrides it,
                 enter/exit: scale 0.98 → 1 with opacity, 200ms ease-in-out
├ DialogHeader   column, gap 8, padding 24 (bottom 12 when a panel follows)
│  ├ DialogTitle        text-xl (20/28) font-semibold
│  └ DialogDescription  text-sm --muted-foreground
├ DialogPanel    scroll area with top/bottom fade; padding 24, top 4 under a
│                header, 24px between children (`space-y-4` = 16px gaps for
│                siblings, 24px padding)
└ DialogFooter   px 24, py 16, 1px top border, `--muted` at 72%,
                 bottom radius 15; row, wrapped, right-aligned, gap 8
                 (reversed column below `sm`)
Close button     `icon` ghost in the top-right inset 8/8, hidden when
                 `showCloseButton` is false
```

Nested dialogs: each open child lifts the parent by 20px, scales it 0.9 and
fades it 10% (`--nested-dialogs`). Below `sm` a dialog becomes a bottom sheet:
full width, no radius, top border only, viewport `grid-rows [1fr auto]` with
48px of top padding.

`Dialog disablePointerDismissal` keeps a click outside from closing it; Escape
and the explicit Cancel/Close still do.

## More control primitives

`Badge` (`components/ui/badge.tsx`) — `rounded-sm` 4px, 1px transparent border,
`font-medium`, icon 14 (`sm:` 12) at 80% opacity. Sizes: `default` h 22 (18)
min-w 22 (18) px 3 text-sm (xs); `sm` h 20 (16) radius 4 text-xs (10px);
`lg` h 26 (22) px 5; `control` h 28 (24) px 7 radius `--control-radius`.
Variants: `default` `--primary` fill; `secondary` `--secondary`;
`destructive` `--destructive` fill with white text; `error`/`info`/`success`/
`warning` the matching token at 8% fill (dark 16%) with its
`-foreground` text; `outline` `--input` border on `--background`
(dark `--input/32`); `label` mixes the thread label colour.

`Toggle` + `ToggleGroup` (`components/ui/toggle.tsx`, `toggle-group.tsx`) —
toggle radius 8, 1px border, `font-medium`, text-base (`sm:` text-sm), icon
18 (16). Sizes: `default` h 36 (32) min-w 36 (32) px 7; `sm` h 32 (28) px 5;
`xs` h 28 (24) px 3 radius 6; `compact` h 28 px 3 radius 6 text-xs;
`segmented` h 24 px 10 radius 6 text-xs. Pressed: `--input` at 64% with
`--accent-foreground`; hover `--accent`; disabled opacity 64%.
Variants: `default` transparent border; `outline` `--input` border on
`--background` with `shadow-xs/5`; `segmented` transparent, text
`--muted-foreground`, pressed `--background` with `shadow-xs/10`;
`pill` `rounded-full` px 12 `font-normal`; `ghost` no shadow.
Group: `default` and `outline` lay children out with 2px gaps (outline merges
adjacent borders by dropping the inner edge); `segmented` wraps them in a
`rounded-lg` `--input/40` strip with 2px padding and 2px gaps.

`Input` (`components/ui/input.tsx`) — wrapper `rounded-lg` 8px, 1px `--input`
border on `--background` (dark `--input/32`), `shadow-xs/5`, inner 1px top
highlight; focus 3px inset `--ring` ring and `--ring` border; `aria-invalid`
`--destructive` border at 36% (64% with focus); disabled opacity 64%. Field
box: h 34 (`sm:` 30), px 11, text-base (`sm:` text-sm), placeholder
`--placeholder`. Sizes `sm` h 30 (26) px 9; `compact` h 28 px 9 radius 6
text-xs; `lg` h 38 (34). `type="number"` hides the spinners.

`Textarea` (`components/ui/textarea.tsx`) — same wrapper; field grows with its
content (`field-sizing-content`), min-h 70 (82 below `sm`), max-h 256, px 11,
py 5, wraps anywhere.

`Menu` (`components/ui/menu.tsx`) — popup `dropdown-glass`, radius 8,
`0 16px 40px -18px rgb(0 0 0 / 55%)` shadow (dark 80% at 44px). `MenuItem`
min-h 32 (28), radius 4, px 8, py 4, gap 8, text-base (`sm:` text-sm),
icon 18 (16) at 80% in `--muted-foreground`; highlighted `--accent` with
`--accent-foreground`; `variant="destructive"` paints the label and its icon
`--destructive-foreground`; disabled opacity 64%. A checkbox item adds a 16px
indicator column, a switch item a `[1fr auto]` grid with 16px gap.

`Combobox` (`components/ui/combobox.tsx`) — trigger is a `Button`; popup is a
`dropdown-glass` card holding a search input, an empty line and a scrolling
list whose height the caller caps (`max-h-72` = 288px in the scheduled-task
destination picker).

`Empty` (`components/ui/empty.tsx`) — centred column, `max-w-sm` = 384px,
`EmptyMedia` 24px below itself and, in the `icon` variant, draws two tilted
copies of the tile behind the real one (±10°, scale 0.84); `EmptyTitle`
text-xl font-semibold; `EmptyDescription` `--muted-foreground`.

`Skeleton` (`components/ui/skeleton.tsx`) — `--muted-foreground` at 15% with
the `skeleton` keyframe animation (skipped under reduced motion); shapes
`block` radius 4, `card` radius 8, `pill` `rounded-full`.
