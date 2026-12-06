# settings-appearance

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.appearance.tsx` → `AppearanceSettingsPanel`
- `apps/web/src/components/settings/AppearanceSettingsPanel.tsx` (540)
- `apps/web/src/components/settings/ThemeSettings.tsx` (1047) — `ThemeLibrary`,
  mode tiles, theme pair grid, import dialog
- `apps/web/src/components/settings/TypographySettings.tsx` (579) —
  `TypographySection`, `FontFamilySettingsRow`
- `apps/web/src/components/settings/ThreadDetailsItemsRow.tsx` (62)
- `apps/web/src/components/settings/SidebarRowLayoutRow.tsx` (992)
- `apps/web/src/components/settings/PanelAnimationsPreview.tsx` (54)
- `apps/web/src/components/settings/AdvancedSettings.tsx`
- `packages/contracts/src/settings.ts` (slider bounds)

Route path: `/settings/appearance`. **Device-only** — no scope sentence. 20
registry rows, the largest settings page after Providers.

## Component tree

```
SettingsPageContainer
├ SettingsSection id="appearance"  variant="plain" hideTitle
│   └ div id=<theme row id> → ThemeLibrary
│       ├ h3 "Color scheme"                 (16px semibold, px 12/16, min-h 28)
│       ├ mode tiles  (grid, 3 columns, 12px gaps)  #appearance
│       ├ header row: h3 "Themes" + [Create theme] [Add theme]
│       └ theme pair grid
├ SettingsSection id="appearance-interface"  "Interface"
│   ├ SettingsRow "Contrast"              #setting-appearance-contrast
│   ├ SettingsRow "Glass opacity"         #setting-glass-opacity
│   ├ SettingsRow "Chat width"            #chat-width
│   ├ SettingsRow "HTML preview width"    #html-preview-width
│   ├ SettingsRow "Thread details"        #thread-details-items
│   ├ SettingsRow "Sidebar thread rows"   #sidebar-row-layout
│   ├ SettingsRow "Effort display"        #effort-display
│   ├ SettingsRow "Render math"           #math-rendering
│   └ AdvancedSettings "Advanced"
│       ├ SettingsRow "Panel animations"           #panel-animations
│       ├ SettingsRow "Environment identification" (anchors #appearance-interface)
│       └ SettingsRow "Composer context"           #composer-context
└ TypographySection → SettingsSection id="typography"  "Typography"
    ├ simple mode: "Interface font", "Monospace font"
    │  advanced mode: "Interface font", "Prompt font", "Code font", "Terminal font"
    ├ SettingsRow "Word wrap"             #word-wrap
    └ AdvancedSettings "Advanced"
        ├ SettingsRow "Separate fonts"    #separate-fonts
        └ SettingsRow "Font smoothing"    #font-smoothing  (macOS only)
```

## Theme library

**Color scheme** — three tiles in a 3-column grid with 12px gaps,
`role="group"`, `aria-label` "Appearance mode". Each tile is a button, radius
12px, 1px border, 8px padding, 6px gap, holding a 140px-tall theme wireframe
preview and a centred 12px medium caption. The System tile's wireframe is split
left/right between the light and dark previews; Light and Dark show one pane.
Captions: **"System"**, **"Light"**, **"Dark"**. `aria-label`s: "Follow the
system appearance", "Use light mode", "Use dark mode". Selected: transparent
border, `--accent` at 30% fill, 2px inset `--ring`, caption `--foreground`.
Unselected: `--border` at 70%, `--card` at 60%, hover `--accent` at 10%, caption
`--muted-foreground`. Focus: 2px `--foreground/60` outline inset 7px.

**Themes** — header row (min-h 32, px 12/16, 20px top padding) with the title
"Themes" and, right-aligned, two `xs outline` buttons: **"Create theme"** with a
`Paintbrush` icon and **"Add theme"** with a `Plus` icon.

The grid below holds one card per built-in theme and one per custom theme or
custom collection. Each card shows the theme's name and a preview, and offers:

- a light/dark variant pair control, `aria-label` "Light and dark theme
  variants", with per-half pickers labelled "Light" and "Dark" and `aria-label`s
  "Choose light variant, `<n>` options, currently `<label>`" / "Use light
  variant, currently `<label>`" (and the dark equivalents), and per-option
  "Use `<label>` for light mode" / "…for dark mode", with ", currently active"
  appended for the current one.
- a use action, `aria-label` "Use `<label>` theme" or, in a collection, "Use
  `<collection>`, `<label>` variant", plus ", currently active".
- tooltips on the use action by what the press does: "Use the first variants for
  light and dark", "Use for both light and dark", "Use for light mode only",
  "Use for dark mode only".
- custom themes only: icon buttons **Duplicate** (`aria-label` "Duplicate
  `<label>`", tooltip "Duplicate theme"), **Edit** ("Edit `<label>`", "Edit
  theme"), **Export** ("Export `<label>`", "Export theme file"), **Remove**
  ("Remove `<label>`" or "Remove themes from `<collection>`", tooltip "Remove
  theme" / "Remove themes").

Failures raise toasts: "Couldn't save theme selection" / "Couldn't remove theme",
both with the body "Try again." (note the typographic apostrophe). Importing
reports a success toast whose title is "`<label>` added" / "`<n>` themes added"
(or "updated") with the imported names joined by ", ".

## Interface rows

**Contrast** and **Glass opacity** share one control shape: a 100%-wide row
(desktop 208px, `sm:w-52`) with 12px gaps holding

- an `output` readout: min-width 48px, radius 6, `--muted` fill, px 8, py 4,
  centred 12px medium monospace tabular numerals, `--foreground`, showing
  `<value>%`;
- a native range input, `class="settings-slider"`, filling the rest. Two CSS
  variables drive the fill: `--settings-slider-progress` (percentage along the
  track) and `--settings-slider-fill-offset` (`0.5 - ratio` rem, so the filled
  part lines up with the thumb).

Contrast: `aria-label` "Contrast", min 50, max 200, step 5, default 100,
description "Adjust the contrast of colors and borders across the interface."
Glass opacity: `aria-label` "Glass opacity", min 40, max 100, default 80,
description "Higher values make menus, dialogs, and the composer more solid."

**Chat width** — Select `size="sm"` in a 160px wrapper, `aria-label` "Chat
width". Options: **"Comfortable (default)"**, "Wide", "Full" (the trigger shows
"Comfortable" without the parenthetical). Description: "Set how wide messages and
the composer can grow on large screens."

**HTML preview width** — Select `size="sm"` in a 160px wrapper, `aria-label`
"HTML preview width". Options: **"Match chat (default)"**, "Wide", "Full".
Description: "Let HTML previews in a chat grow wider than its messages, which
stay centered."

**Thread details** — control is a menu trigger: `outline sm` button, full width /
160px, content justified between, text "`<n>` of `<total>` on" plus a
`ChevronDown`, `aria-label` "Thread details: `<n>` of `<total>` on". The menu
lists every thread-details item with a checkbox each (see `THREAD_DETAILS_ITEMS`
in `components/chat/threadDetailsItems`). Description: "Choose what the thread
details card shows. On the card, right-click for this list or drag an item to
move it." Reset `aria-label` "Reset thread details to default", shown when either
visibility or order differs from the default.

**Sidebar thread rows** — control is a dialog trigger: `outline sm` button, full
width / 160px, label **"Customize"**. Description: "Choose what sidebar thread
cards show, and where." The dialog (`max-w-3xl` = 768px) is titled **"Sidebar
thread rows"** with the description "Choose what each thread row shows, and
where.", holds the drag-and-drop row-layout editor, and has a bare footer whose
reset button is disabled while the layout is default. Reset `aria-label` "Reset
sidebar thread rows to default".

**Effort display** — Select `size="sm"` in a 160px wrapper, `aria-label` "Effort
display". Options **"Word (default)"** and "Bars". Description: "Show reasoning
effort in the composer as its name, such as High, or as bars."

**Render math** — Switch, `aria-label` "Render math". Description: "Typeset LaTeX
math, such as $x^2$ or \\[x^2\\], in messages and Markdown previews. The composer
keeps TeX source editable."

### Advanced fold (Interface)

**Panel animations** — control is a grid: below `sm` two columns `80px
minmax(0,1fr)` with 12px gaps, on desktop `112px 208px` with 16px gaps. Left
cell is a live `PanelAnimationsPreview` driven by the current duration; right
cell is a readout (min-width 64px, same chip styling, showing "`<n>` ms") plus
the range slider, `aria-label` "Panel animation duration", min 0, max 400,
default 0. Description: "Set how fast panels open and close."

**Environment identification** — Select `size="sm"`, full width / 160px,
`aria-label` "Environment identification". The option list depends on the running
channel: on a dev build "Dev artwork", "Nightly artwork", "Version pill", "None";
on nightly "Nightly artwork", "Dev artwork", "Version pill", "None"; on a release
build "None", "Nightly artwork", "Dev artwork" (the `artwork` value is labelled
as the current channel's art, or "None" on a release build). Descriptions:

- a custom theme hides artwork, on a staged build: "Only built-in themes show
  artwork, so this theme shows the version pill."
- a custom theme hides artwork, otherwise: "Only built-in themes show artwork."
- staged build: "Choose how Dev and Nightly environments are identified."
- otherwise: "Show Dev or Nightly artwork in the sidebar header."

**Composer context** — Switch, `aria-label` "Keep composer context visible in
active threads". Description: "Keep branch and worktree controls below the
composer after a thread starts."

## Typography section

Two shapes, chosen by a device-local flag (`TYPOGRAPHY_ADVANCED_STORAGE_KEY`,
also forced on when a search target needs an advanced row):

- **simple:** "Interface font" (with a prompt-font preview) and "Monospace font"
  (title and reset label say "Monospace font"; description "Code blocks, diffs,
  file previews, and the terminal."; previews for code and terminal).
- **advanced:** "Interface font", "Prompt font", "Code font", "Terminal font".

Each font row (`FontFamilySettingsRow`) carries a family control and a size
control:

- family: when the browser grants font enumeration, a `FontFamilyPicker`
  (searchable list of installed families, `aria-label` "`<title>` family",
  monospace-only where required); otherwise a text `Input size="sm"`,
  `maxLength` 200, autocomplete and autocapitalise off, same `aria-label`. The
  text field commits 400ms after the last keystroke, on blur, or on `Enter`; a
  family that is not installed (or not monospace where required) is rejected and
  the field is marked `aria-invalid` while it holds such a draft.
- size: a numeric control labelled "Interface font size" / "Prompt font size" /
  "Code font size" / "Terminal font size" with the contract's min and max.
- a preview block rendering sample text in the chosen family and size.
- one reset arrow for the pair, `aria-label` "Reset interface font to default"
  (and the matching labels for prompt, code, monospace, terminal), shown when
  either family or size differs.

Descriptions: interface "Everything outside code blocks and the terminal.";
prompt "Only the box you write prompts in. Mono works well here."; terminal
"Terminal output, independent from code blocks and diffs."; monospace (simple
mode) as above.

**Word wrap** — Switch, `aria-label` "Wrap code, diffs, and file previews by
default". Description: "Wrap long lines in code blocks, diffs, and file previews
by default."

**Separate fonts** (Advanced) — Switch, `aria-label` "Separate fonts", checked
when advanced typography is on. Description: "Set the prompt, code, and terminal
fonts separately instead of one monospace font." Toggling it swaps the font rows
above between the simple and advanced shapes.

**Font smoothing** (Advanced, macOS only) — Switch, `aria-label` "Font
smoothing". Description: "Use thinner grayscale text smoothing instead of the
macOS default."

## States

- No loading or error state; theme and font writes are local. Theme save/remove
  failures and import results are toasts.
- Font enumeration has three states (granted → picker; denied or unsupported →
  text input; a pending draft → `aria-invalid`).
- Typography has the simple/advanced split; both Advanced folds are closed by
  default and open on a search jump.
- A custom theme suppresses environment artwork, which rewrites the
  environment-identification description.
- Reset arrows: contrast, glass opacity, chat width, HTML preview width, thread
  details, sidebar rows, effort display, math, panel animations, environment
  identification, composer context, and one per font row.

## Interactions and keyboard

- Mode tiles: click or `Enter`/`Space`; `aria-pressed` marks the active one.
- Sliders: drag, arrows step (5 for contrast, 1 elsewhere), `Home`/`End`.
- Theme cards: click to use, per-half pickers for light/dark, icon buttons for
  duplicate/edit/export/remove on custom themes.
- "Add theme" opens the import dialog; "Create theme" opens the theme editor
  seeded from the active theme.
- The sidebar-rows dialog supports pointer drag to reorder; cancelling the dialog
  cancels an in-flight drag.

## Data

No RPC tags. Device settings keys: `appearanceContrast`, `glassOpacity`,
`chatWidth`, `htmlPreviewWidth`, `effortDisplay`, `mathRenderingEnabled`,
`panelAnimationDurationMs`, `environmentIdentificationMode`,
`persistComposerContextStrip`, `fontFamilySans`, `fontSizeInterface`,
`fontFamilyPrompt`, `fontSizePrompt`, `fontFamilyCode`, `fontSizeCode`,
`fontFamilyTerminal`, `fontSizeTerminal`, `fontSmoothing`, `wordWrap`, the
thread-details visibility and order records, and the sidebar row layout record.
Theme selection goes through `useTheme()` (`appearanceMode`, `theme`,
`themeHalves`) and custom themes through `useCustomThemes()`; the advanced
typography flag lives in local storage, not settings.

## Checklist

1. Section order: the untitled theme block, "Interface", "Typography".
2. Three appearance tiles, equal width, 140px-tall wireframes, System split
   left/right; the selected tile has a 2px inset ring and `--accent/30` fill.
3. "Themes" header carries "Create theme" (paintbrush) and "Add theme" (plus) as
   xs outline buttons.
4. Contrast and glass-opacity rows show a monospace percentage chip (min 48px)
   left of a 208px slider; contrast steps by 5 between 50 and 200, opacity
   between 40 and 100.
5. Panel-animation row shows a live preview beside a "`<n>` ms" chip and a 0-400
   slider.
6. Option labels keep their "(default)" suffix in the list only: "Comfortable
   (default)", "Match chat (default)", "Word (default)".
7. Thread-details button reads "`<n>` of `<total>` on" with a chevron; sidebar
   rows button reads "Customize".
8. Typography shows two font rows in simple mode and four in advanced; the
   monospace row's title changes with the mode.
9. Font family control is a picker when enumeration is granted and a text field
   otherwise, and an unknown family is never saved.
10. "Font smoothing" row appears only on macOS.
11. Both Advanced folds are collapsed by default and open when a search lands
    inside them.
12. No scope sentence on this page.
