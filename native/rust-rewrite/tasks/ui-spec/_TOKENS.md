# Shared scale and tokens for every UI spec

Every `<screen_id>.md` in this folder gives pixels and token names against this
file. Read it once; the screen docs do not repeat it.

Originals read: `apps/web/src/index.css`, `apps/web/vite/tailwind.ts`,
`apps/web/src/themePalette.ts`, `apps/web/src/components/ui/button.tsx`,
`apps/web/src/components/ui/empty.tsx`, `apps/web/src/components/ui/sidebar.tsx`.

Reproduce any number here with the lever:

```
python3 -I native/rust-rewrite/tools/ui-spec/tw_px.py tokens
python3 -I native/rust-rewrite/tools/ui-spec/tw_px.py class "h-9 px-2.5 rounded-md text-2xs bg-sidebar"
python3 -I native/rust-rewrite/tools/ui-spec/tw_px.py check apps/web/src/index.css
```

## Scale

Tailwind v4, loaded as a Vite plugin (`vite/tailwind.ts`); there is no
`tailwind.config.*`. The theme lives in `@theme` / `@theme inline` blocks in
`index.css`.

| Thing | Value | Where |
| --- | --- | --- |
| root font size | 16px | browser default, not overridden |
| `--spacing` step | 4px (0.25rem) | Tailwind stock; `index.css` does not set it |
| `--radius` | 8px (0.5rem) | `index.css:1160` |
| `--control-radius` | 8px (0.5rem) | `index.css:108` |
| `--app-scrollbar-width` | 6px | `index.css:99` |

So `p-2` = 8px, `gap-2.5` = 10px, `h-9` = 36px, `size-4` = 16px, `-mt-1` = -4px.

### Radii (`index.css:303-308`, derived from `--radius`)

`rounded-sm` 4px, `rounded-md` 6px, `rounded-lg` 8px, `rounded-xl` 12px,
`rounded-2xl` 16px, `rounded-3xl` **20px**, `rounded-full` 9999px.
A bare `rounded` is still Tailwind's 4px.

`rounded-3xl` is 20px here, not Tailwind's stock 24px. Do not use the stock table.

### Font sizes (px font / px line-height)

Four sizes below `text-xs` are this repo's own (`index.css:193-200`):

`text-5xs` 7/7, `text-4xs` 8/8, `text-3xs` 10/14, `text-2xs` 11/16.

Stock above that: `text-xs` 12/16, `text-sm` 14/20, `text-base` 16/24,
`text-lg` 18/28, `text-xl` 20/28, `text-2xl` 24/32, `text-3xl` 30/36.

Fonts (`index.css:180-185`, mirrored in `appearanceFonts.ts`, overridable from
Settings > Appearance at runtime):

- `--font-sans`: `-apple-system, BlinkMacSystemFont, "Inter Variable", "Segoe UI", system-ui, sans-serif`
- `--font-mono`: `ui-monospace, "SF Mono", "SFMono-Regular", Menlo, Consolas, "Liberation Mono", monospace`

## Geometry custom properties (`index.css:98-162`)

Named so sidebar, palette, tooltip and toolbar cannot drift apart. Port them as
named constants, not as inlined numbers.

| Property | Value | Note |
| --- | --- | --- |
| `--control-radius` | 8px | every button and pill |
| `--sidebar-content-inset` | 8px | sidebar card vertical padding |
| `--sidebar-control-gap` | 8px | |
| `--sidebar-row-content-inset` | 10px | sidebar card horizontal padding |
| `--command-shell-inset` | 8px | command palette shell |
| `--command-content-inset` | 16px | command palette content |
| `--floating-content-inset` | 12px | popovers |
| `--workspace-topbar-height` | 52px | `max(40px, titlebar-area-height)` under Window Controls Overlay |
| `--workspace-titlebar-control-size` | 28px (1.75rem) | 32px under `max-sm` |
| `--workspace-titlebar-control-gap` | 12px | |
| `--workspace-titlebar-scroll-fade-height` | 24px | |
| `--chat-content-max-width` | 736px (46rem) default; **1152px (72rem) at `:root[data-chat-width=wide]`, `100%` at `data-chat-width=full`** | the chat column |
| `--html-preview-max-width` | same as above by default; own overrides `72rem` / `100%` at `:root[data-html-preview-width=…]` | the HTML preview lane |
| `--thread-details-panel-width` | 280px (17.5rem) | |
| `--workspace-gutter` | 12px, **20px** at `sm` and up | plus `env(safe-area-inset-*)` |
| `--z-sheet` | 46 | |
| `--glass-blur` | 12px light / 16px dark | |
| `--glass-opacity` | 80% | |
| `--glass-saturation` | 1.14 light / 1.08 dark | |

Z order, stated in `index.css:120-124`: bottom terminal drawer 45, docked
sheets 46, floating preview player 47-49, dialogs and popovers 50 and up,
Base UI modal backdrop 129, popups 130.

## Colour tokens

Defined in `index.css:1158-1275`: a light `:root` block with a `@variant dark`
override inside it. A GPUI theme needs one entry per row with both values. Every
value below is the literal from source; `color-mix` and `--alpha` arguments are
reproduced as written, not pre-flattened, because the built-in themes and
`themePalette.ts` re-derive them.

| Token | Light | Dark |
| --- | --- | --- |
| `--background` | `--color-zinc-25` = `oklch(99.2% 0 0)` | `#000` |
| `--foreground` | `--color-zinc-900` | `--color-neutral-100` |
| `--card` | `--color-white` | `mix(neutral-950 97%, white)` |
| `--card-foreground` | `--color-zinc-900` | `--color-neutral-100` |
| `--popover` | `--color-white` | `mix(neutral-950 97%, white)` |
| `--popover-foreground` | `--color-zinc-900` | `--color-neutral-100` |
| `--surface-raised` | `mix(card 20%, transparent)` | `mix(neutral-950 97%, white)` |
| `--primary` | `oklch(0.488 0.217 264)` | `oklch(0.571 0.21 264)` |
| `--primary-foreground` | `--color-white` | inherited |
| `--secondary` | `--color-zinc-50` | `white / 3%` |
| `--secondary-foreground` | `--color-zinc-800` | `--color-neutral-100` |
| `--muted` | `--color-zinc-50` | `white / 3%` |
| `--muted-foreground` | `--color-zinc-500` | `--color-neutral-400` |
| `--accent` | `--color-zinc-100` | `white / 4%` |
| `--accent-foreground` | `--color-zinc-900` | `--color-neutral-100` |
| `--border` | `--color-zinc-200` | `white / 8%` |
| `--input` | `--color-zinc-300` | `white / 11%` |
| `--ring` | `--primary` | inherited |
| `--placeholder` | `--muted-foreground` | inherited |
| `--secondary-label` | `--muted-foreground` | inherited (`#8f8f8f` inside `[data-app-sidebar]`) |
| `--icon-muted` | `--muted-foreground` | inherited |
| `--message-surface` | `mix(zinc-200 55%, zinc-100)` | `mix(neutral-950 92%, white)` |
| `--message-foreground` | `--foreground` | inherited |
| `--message-action` | `--primary` | inherited |
| `--message-action-hover` | `mix(primary 90%, background)` | inherited |
| `--error` | `--color-red-500` | `mix(red-500 90%, white)` |
| `--error-foreground` | `--color-red-700` | `--color-red-400` |
| `--error-surface` | `mix(error 8%, transparent)` | `mix(error 16%, transparent)` |
| `--tool-error-icon` | `--error` | `#fca5a5` |
| `--destructive` | `--error` | inherited |
| `--info` / `--info-foreground` | `blue-500` / `blue-700` | / `blue-400` |
| `--success` / `--success-foreground` | `emerald-500` / `emerald-700` | / `emerald-400` |
| `--warning` / `--warning-foreground` | `amber-500` / `amber-700` | / `amber-400` |
| `--warning-surface` | `mix(warning 8%, transparent)` | `mix(warning 16%, transparent)` |
| `--guest` / `--guest-foreground` | `fuchsia-500` / `fuchsia-600` | / `fuchsia-300` |
| `--guest-surface` | `mix(guest 14%, message-surface)` | inherited |
| `--update` / `--update-foreground` | `--primary` / `--primary` | / `blue-400` |
| `--code-background` | `mix(card 90%, background)` | inherited |
| `--terminal-cursor` | `rgb(38 56 78)` | `rgb(180 203 255)` |
| `--terminal-selection-background` | `rgb(37 63 99 / 20%)` | `rgb(180 203 255 / 25%)` |

### Sidebar tokens

The default `:root` values, then an `[data-app-sidebar]` block (`index.css:1277-1323`)
that re-pins them so the app sidebar and portaled mobile sheets share one
hierarchy whatever theme is active. The `[data-app-sidebar]` values are the ones
the shell actually renders with.

| Token | `[data-app-sidebar]` light | `[data-app-sidebar]` dark |
| --- | --- | --- |
| `--sidebar` | `--color-zinc-50` | `--card` = `#000` |
| `--sidebar-foreground` | `--color-zinc-900` | `#f1f3f7` |
| `--sidebar-muted-foreground` | `--color-zinc-500` | `#a3a3a3` |
| `--sidebar-control-surface` | `--color-zinc-100` | `--muted` = `#0a0a0a` |
| `--sidebar-row-hover` | `--color-zinc-25` | `mix(contrast-foreground 8%, transparent)` |
| `--sidebar-row-active` | `--color-white` | `mix(contrast-foreground 11%, transparent)` |
| `--sidebar-row-selected` | `--color-white` | `mix(contrast-foreground 7%, transparent)` |
| `--sidebar-border` | `--color-zinc-200` | `white / 8%` |
| `--sidebar-stage-fade` | `--sidebar` | `--card` |
| `--sidebar-icon-color` | `mix(contrast-sidebar-muted-foreground 85%, sidebar)` | same formula |

Note the dark sidebar hover/active/selected are *alpha* mixes over the canvas,
not opaque fills: a row drawn with an opaque grey will not match.

## Contrast and appearance

`--appearance-contrast-base` 100%, `--appearance-contrast-boost` 0%,
`--appearance-contrast-border-boost` 0%, `--appearance-contrast-target` `black`
(light) / `white` (dark). Settings > Appearance raises the boosts; text colours
go through `color-mix(in oklab, <token> var(--appearance-contrast-base), <surface>)`
(`index.css:1736`). A GPUI port that hard-codes resolved colours loses this
control; carry the boost as a theme parameter.

## Button system (`components/ui/button.tsx`)

Base: `inline-flex shrink-0 cursor-pointer items-center justify-center gap-2`
(8px gap), `rounded-[var(--control-radius)]` = 8px, `border` 1px,
`font-medium`, `text-base` (16px) dropping to `text-sm` (14px) at `sm`,
`focus-visible:ring-2 ring-inset ring-ring ring-offset-1 ring-offset-background`,
`disabled:opacity-64`, active scale `0.97`, default icon size 18px dropping to
16px at `sm`. On a coarse pointer an invisible `::after` enforces a 44x44px hit
target.

Sizes (mobile / `sm` and up):

| `size` | Height | Padding | Text | Icon |
| --- | --- | --- | --- | --- |
| `default` | 36 / 32 | `px` 11px | 16 / 14 | 18 / 16 |
| `lg` | 40 / 36 | `px` 13px | 16 / 14 | |
| `xl` | 44 / 40 | `px` 15px | 18 / 16 | 20 / 18 |
| `sm` | 32 / 28 | `px` 9px, gap 6 | 16 / 14 | |
| `xs` | 28 / 24 | `px` 7px, gap 6 | 14 / 12 | 16 / 14 |
| `compact` | 28 | `px` 7px, gap 6, radius 6 | 12 | 14 |
| `micro` | 20 | `px` 5px, gap 6, radius 4 | 11 | 12 |
| `icon` | 36 / 32 square | | | |
| `icon-lg` | 40 / 36 | | | |
| `icon-sm` | 32 / 28 | | | |
| `icon-xs` | 28 / 24 | | | 16 / 14 |
| `icon-micro` | 20, radius 4 | | | 12 |
| `icon-tiny` | 16 | | | 12 |
| `icon-xl` | 44 / 40 | | | 20 / 18 |
| `multiline` | min 36 / 32 | `px` 11, `py` 5, wraps | | |

Variants worth naming: `default` (primary fill, 1px white/16% inset highlight,
`shadow-xs`, hover `primary/90`), `outline` (`border-input bg-popover`,
`shadow-xs/5`, hover `accent/50`), `ghost` (transparent border, `text-foreground`,
hover `bg-accent`), `ghost-muted` (same, `text-muted-foreground`, hover
`text-foreground`), `ghost-destructive`, `ghost-warning`, `destructive`,
`media-navigation` (`bg-black/65 text-white ring-1 ring-white/20`, used by the
sidebar trigger over a stage backdrop).

## Empty state (`components/ui/empty.tsx`)

`Empty`: `flex flex-1 flex-col items-center justify-center text-center text-balance`.
Sizes: `compact` min-height 256px, gap 16, padding 24 (40 at `md`), title
17px/24, description 13px/18; `default` gap 24, padding 24 (48 at `md`);
`hero` same as default with the title at 24px, 30px at `sm` and up.
`EmptyHeader` max-width 384px (`max-w-sm`). `EmptyDescription` `text-sm`
`text-muted-foreground`, 4px top margin after a title. `EmptyContent` max-width
384px, gap 16, `text-sm`.

## Default keybindings (`packages/shared/src/keybindings.ts:58-160`)

`mod` is Cmd on macOS, Ctrl elsewhere. `when` is a boolean expression over
context flags (`terminalFocus`, `previewFocus`, `rightPanelOpen`, `composerFocus`,
`turnRunning`, `draftThreadRoute`, `modelPickerOpen`, `editableFocus`,
`usagePageOpen`, `isMac`, `isDesktop`). The whole table, verbatim:

| Key | Command | When |
| --- | --- | --- |
| `mod+b` | `sidebar.toggle` | |
| `f6` / `mod+f6` | `workspace.focusNext` | |
| `shift+f6` / `mod+shift+f6` | `workspace.focusPrevious` | |
| `mod+[` | `navigation.back` | `!terminalFocus` |
| `mod+]` | `navigation.forward` | `!terminalFocus` |
| `mod+j` | `terminal.toggle` | |
| `mod+alt+b` | `rightPanel.toggle` | |
| `mod+alt+e` | `rightPanel.toggleMaximized` | |
| `mod+shift+b` | `threadPanel.toggle` | `!terminalFocus` |
| `mod+t` | `rightPanel.new` | `rightPanelOpen && !terminalFocus` |
| `mod+d` | `terminal.split` | `terminalFocus` |
| `mod+shift+d` | `terminal.splitVertical` | `terminalFocus` |
| `mod+shift+d` | `composer.dictation` | `!terminalFocus` |
| `mod+n` | `terminal.new` | `terminalFocus` |
| `mod+w` | `terminal.close` | `terminalFocus` |
| `ctrl+alt+[` / `ctrl+alt+]` | `terminal.previous` / `terminal.next` | `terminalFocus && !isMac` |
| `cmd+shift+[` / `cmd+shift+]` | `terminal.previous` / `terminal.next` | `terminalFocus && isMac` |
| `mod+w` | `rightPanel.close` | `!terminalFocus` |
| `mod+shift+t` | `view.reopenClosed` | |
| `mod+d` | `diff.toggle` | `!terminalFocus` |
| `mod+shift+j` | `preview.toggle` | |
| `mod+r` | `preview.refresh` | `previewFocus` |
| `mod+l` | `preview.focusUrl` | `previewFocus` |
| `mod+=` / `mod++` | `preview.zoomIn` | `previewFocus` |
| `mod+-` | `preview.zoomOut` | `previewFocus` |
| `mod+0` | `preview.resetZoom` | `previewFocus` |
| `mod+f` | `preview.find` | `previewFocus` |
| `mod+k` | `commandPalette.toggle` | `!terminalFocus` |
| `mod+p` | `filePicker.toggle` | `!terminalFocus` |
| `mod+shift+f` | `projectSearch.toggle` | `!terminalFocus` |
| `mod+u` | `usage.open` | `!terminalFocus` |
| `mod+alt+a` | `theme.select` | `!terminalFocus` |
| `mod+alt+shift+a` | `appearance.cycle` | `!terminalFocus` |
| `mod+alt+shift+t` | `themeEditor.toggle` | |
| `mod+s` | `composer.stash` | `!terminalFocus` |
| `mod+shift+enter` | `thread.steerQueuedMessage` | `!terminalFocus` |
| `alt+arrowup` | `thread.editQueuedMessage` | `composerFocus` |
| `mod+enter` | `composer.sendAlternate` | `composerFocus && turnRunning` |
| `mod+enter` | `composer.sendBackground` | `composerFocus && draftThreadRoute` |
| `mod+alt+enter` | `composer.sendBackground` | `composerFocus && draftThreadRoute` |
| `mod+alt+enter` | `composer.sendAndNewThread` | `composerFocus && !draftThreadRoute` |
| `mod+n` / `mod+shift+o` | `chat.new` | `!terminalFocus` |
| `mod+shift+n` | `chat.newLocal` | `!terminalFocus` |
| `mod+alt+n` | `chat.newWithoutProject` | `!terminalFocus` |
| `mod+f` | `chat.find` | `!terminalFocus && !previewFocus` |
| `mod+shift+m` | `modelPicker.toggle` | `!terminalFocus` |
| `mod+shift+h` | `composer.host` | `!terminalFocus` |
| `mod+shift+e` | `composer.effort` | `!terminalFocus` |
| `mod+shift+a` | `composer.mode` | `!terminalFocus` |
| `mod+shift+x` | `composer.workspace` | `!terminalFocus` |
| `mod+shift+g` | `composer.branch` | `!terminalFocus` |
| `mod+shift+l` | `composer.previousWorktree` | `!terminalFocus` |
| `mod+shift+k` | `pullRequest.copyNumber` | `!terminalFocus` |
| `mod+shift+arrowup` / `arrowdown` | `modelPicker.previousProvider` / `nextProvider` | `modelPickerOpen` |
| `mod+o` | `editor.openFavorite` | |
| `mod+shift+[` / `mod+shift+]` | `thread.previous` / `thread.next` | |
| `mod+shift+c` | `thread.copyReference` | `!terminalFocus` |
| `mod+shift+s` | `thread.settle` | `!terminalFocus` |
| `mod+shift+p` | `thread.pin` | `!terminalFocus` |
| `mod+z` | `thread.undo` | `!terminalFocus && !editableFocus` |
| `mod+1` … `mod+9` | thread jump 1-9 | `!modelPickerOpen && isDesktop` |
| `mod+1` … `mod+9` | model picker jump 1-9 | `modelPickerOpen && isDesktop` |
| `c` / `t` / `l` | `usage.cost` / `usage.tokens` / `usage.limits` | `usagePageOpen` |
| `mod+shift+1`…`4` | `usage.period.day` / `week` / `month` / `quarter` | `usagePageOpen` |

Two rules share `mod+d`, `mod+w`, `mod+n`, `mod+f`, `mod+shift+d` and `mod+1`-`9`;
`when` disambiguates. A port that drops `when` will fire the wrong command.

## i18n

`gt-react` ("general translation"). English is the literal in source: `<T>text</T>`,
`gt\`text\``, `msg("text")`. `apps/web/src/i18n/translations/<locale>.json` maps a
content hash to the translated string, so there are **no English key names to
resolve** — the strings quoted in the screen docs are the source literals, which
are the English UI text. `gt({ context: "…" })\`Word\`` disambiguates a homonym
for translators and does not change the English.

11 locales ship: de, es, fr, ja, ko, pl, pt-BR, ru, sv, zh, plus source English.
Locale resolution: `i18n/runtime.ts` reads the `language` client setting, then
`navigator.languages`, then the desktop bridge's preferred system languages.
