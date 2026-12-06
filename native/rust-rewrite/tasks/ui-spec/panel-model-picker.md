# panel-model-picker — the provider and model picker

Read `_TOKENS.md` first. The trigger lives in the composer controls bar; see
`panel-composer.md`.

## Files read

- `apps/web/src/components/chat/ModelPickerContent.tsx` (1264) — the popup
- `apps/web/src/components/chat/ModelPickerSidebar.tsx` (250) — the provider rail
- `apps/web/src/components/chat/ModelListRow.tsx` — one model row
- `apps/web/src/components/chat/ProviderModelPicker.tsx` — the trigger and popup shell
- `apps/web/src/components/chat/ComposerControlsBar.tsx:185-250` — how the composer
  configures it
- `apps/web/src/keybindings.ts:358-370` — `modelPickerJumpCommandForIndex`
- `packages/shared/src/keybindings.ts:121-149` — the `modelPicker.*` commands

## Route path

None. A popup anchored to the composer's model trigger; the same content is reused
docked (full width on a narrow viewport) and in settings.

## Component tree

```
TooltipProvider                              one provider, so moving between the rail's
                                             icons does not repeat the hover delay
├ WindowKeyDownListener onKeyDown=onWindowKeyDown
└ div data-model-picker-content="true"  ref=pickerContentRef
     relative flex w-screen max-w-90 (360px) flex-row overflow-hidden
     docked:   max-sm:h-56 (224px) max-sm:w-full max-sm:max-w-none
     floating: max-h-86.5 (346px)
     inline height, floating only:
       while searching → height = the height captured when search began
       otherwise → min-height =
         min(var(--spacing) * (tallestTabUnits + 15.5) + 1px,
             var(--spacing) * 86.5)
       (docked, the popup owns the height; a minimum would overflow a short window)
  ├ [showSidebar] ModelPickerSidebar
  └ Combobox inline
    └ div flex min-h-0 flex-1 flex-col overflow-hidden bg-muted/40
         + border-l border-border/70 when the sidebar is shown
      ├ ComboboxSearchInput placeholder="Search models..."
      ├ ModelPickerList (virtualized)  → rows, see below
      ├ ModelPickerProviderNotices
      └ props.listFooter               (the composer passes ComposerPickerFooter)
```

`LIST_CHROME_UNITS = 15.5` spacing steps (62px) is the chrome the list adds around its
tallest tab when sizing the popup.

### The provider rail (`ModelPickerSidebar`)

```
Toolbar.Root data-model-picker-sidebar="true" orientation="vertical"
   aria-label="Providers"
   w-11 (44px) shrink-0 overflow-hidden bg-muted/30
└ div h-full overflow-y-auto overscroll-contain, scrollbar hidden in every engine
     ([-ms-overflow-style:none] [scrollbar-width:none] [&::-webkit-scrollbar]:hidden)
  └ div relative flex min-h-full flex-col gap-1 (4px) p-1 (4px)
    ├ [selection indicator] div data-model-picker-selected-indicator="true"
    │    pointer-events-none absolute right-1 z-10 h-5 (20px) w-0.75 (3px)
    │    rounded-full bg-primary transition-[top] duration-200 ease-out
    │    inline top = selectedItem.offsetTop + height/2 − 10
    ├ [showFavorites] div data-model-picker-provider="favorites"
    │   └ Toolbar.Button  aspect-square w-full rounded-md (6px)
    │        hover:bg-foreground/10 focus-visible:bg-foreground/10
    │        aria-label "Favorites", aria-pressed when selected
    │     └ StarIcon size-5 (20px) fill-current
    ├ [showFavorites] div border-b border-border/70 aria-hidden
    └ one div per provider instance, data-model-picker-provider={instanceId}
       └ Toolbar.Button  same shape; disabled adds
            opacity-50 cursor-not-allowed hover:bg-transparent
          └ ProviderInstanceIcon  className size-6 (24px), icon size-5 (20px)
               indicatorBackground:
                 hovered and enabled → var(--muted)
                 selected            → var(--background)
                 otherwise           → color-mix(in oklab, var(--muted) 30%, transparent)
               with an accent colour, badge gets h-3 min-w-3 px-0.5 text-5xs (7px/7)
```

The indicator position is **measured from the DOM** in a layout effect and re-measured
when the entries, the selection or the favorites flag change — a port can compute it
directly from the row metrics instead.

A disabled button is wrapped in `<span class="relative block w-full">` so its tooltip
still fires. Tooltips sit on the **left** with an 8px side offset, centre-aligned.

### Rows in the list

| row | shape |
| --- | --- |
| legacy "show more" section | `ComboboxItem hideIndicator group w-full cursor-pointer` with one `text-sm leading-snug text-muted-foreground group-hover:text-foreground group-data-highlighted:text-foreground` span reading `Show more` / `Show less`, and `aria-expanded` |
| sub-provider section | the name in `min-w-0 truncate text-sm font-normal leading-snug`, an `Unavailable` outline badge when it cannot be used, a second line `mt-1 text-xs font-normal leading-snug text-muted-foreground` with the reason or `{n} model` / `{n} models`, and a `ChevronRightIcon size-4` that rotates 90° when expanded (absent when unavailable) |
| separator | `<div class="h-0.5" />` (2px) |
| model | `ModelListRow`, below |
| empty | `ComboboxEmpty class="empty:h-0"` with the empty label |

`ModelListRow`:

```
ComboboxItem hideIndicator selectedFill={false}
  group relative w-full !min-w-0 max-w-full cursor-pointer
  disabled when a disabled reason exists, and then
    data-disabled:pointer-events-auto data-disabled:cursor-not-allowed
    (so the row still shows its tooltip)
├ ProviderInstanceIcon  size-4 (16px) both outer and icon
│    indicatorBackground var(--popover)
│    badge at right/bottom −0.125rem (−2px), h-3 min-w-3 px-0.5 text-5xs
├ div flex min-w-0 flex-1 items-center gap-2 text-left
│ ├ div min-w-0 truncate text-sm font-normal leading-snug
│ │    the display model name; `title` is set on pointer-enter **only when the
│ │    text is actually cut off** (scrollWidth > clientWidth)
│ │  └ span.sr-only ", {providerDisplayName}"   (the logo is decorative)
│ ├ [selected] CheckIcon size-3.5 (14px)
│ ├ [subProvider] span min-w-0 shrink truncate text-xs text-muted-foreground/70
│ ├ [new] span rounded border border-update/35 bg-update/15 px-0.5 py-px
│ │        text-3xs (10px/14) font-bold uppercase leading-none tracking-wide
│ │        text-update-foreground ; text `New`, aria-label `New model`
│ └ [unavailable] Badge variant="outline" size="sm" — `Unavailable`
└ div flex shrink-0 items-center gap-1.5
  ├ favourite toggle — Button size="icon-xs" variant="ghost-muted"
  │    StarIcon size-3.5 (14px), sm:size-3 (12px)
  │    favourite → fill-current text-warning
  │    hidden until hover unless it is a filled star outside the Favorites tab:
  │      opacity-0 group-hover:opacity-100 group-data-highlighted:opacity-100
  │      in-focus-visible:opacity-100 pointer-coarse:opacity-100
  │    its click and keydown both stopPropagation so the row is not selected
  └ [jumpLabel] Kbd with the `Mod+N` chord for that row's index
```

### Provider notices (below the list)

With provider-setup entries: `div max-h-44 (176px) shrink-0 overflow-y-auto
border-t border-border/70 p-2`, one block per entry at `px-1 py-1.5 text-xs
leading-snug`, the status message in `line-clamp-3 text-muted-foreground`, then an
`InlineButton mt-1` reading `Set up {provider}` when there is more than one entry and
`Open provider setup` when there is one. Without setup entries, the `ComboboxEmpty`
takes the slot instead.

Update-required notices follow as `p shrink-0 border-t border-border/70 px-3 py-2
text-xs leading-snug text-muted-foreground`, each with the server's notice text and,
when the update can be done in app, a trailing `InlineButton` reading
`Provider settings` that closes the picker and navigates to `/settings/providers`.

## Visible strings (verbatim)

| string | where |
| --- | --- |
| `Providers` | the rail's `aria-label` |
| `Favorites` | the rail's favorites button label and tooltip |
| `Search models...` | the search input placeholder |
| `Show more` / `Show less` | the legacy-models section toggle |
| `Unavailable` | badge on a sub-provider section or a model that cannot be selected |
| `{n} model` / `{n} models` | sub-provider section subtitle |
| `New` | badge on a newly added model |
| `New model` | that badge's `aria-label` |
| `Add to favorites` / `Remove from favorites` | the star button's label and tooltip |
| `No favorites yet` | empty label in the Favorites tab, when not searching |
| `Searching project models...` | empty label while the workspace scan runs |
| `No models found` | empty label otherwise |
| `Set up {provider}` | setup action with more than one entry |
| `Open provider setup` | setup action with a single entry |
| `Provider settings` | the update-notice link |
| `Model: {name}` | the live-region announcement on selection |
| `{provider} is unavailable in this thread. Start a new thread to switch providers.` | tooltip on a provider locked out by the thread |

Unavailable-instance tooltips (`describeUnavailableInstance`), in order:

| condition | string |
| --- | --- |
| disabled in settings, or `status === "disabled"` | `{label}: Disabled in settings.` |
| ready and available | `{label}` alone |
| `status === "error"` with a message | `{label}: Unavailable. {message}` |
| `status === "warning"` with a message | `{label}: Limited. {message}` |
| any other status with a message | `{label}: Not ready. {message}` |
| `error`, no message | `{label}: Unavailable.` |
| `warning`, no message | `{label}: Limited.` |
| otherwise, no message | `{label}: Not ready.` |

## States

| state | rendering |
| --- | --- |
| floating | `max-w-90` (360px), `max-h-86.5` (346px), min-height computed from the tallest tab |
| docked, narrow | `max-sm:h-56 max-sm:w-full max-sm:max-w-none` — fixed 224px, full width |
| searching | the popup height is **frozen** at whatever it measured when the first keystroke landed, so the list does not jump as results narrow |
| sidebar hidden | the content loses its left border; one provider only |
| provider selected | a 3×20px `primary` pill on the rail's right edge, animating its `top` over 200ms |
| instance disabled by the thread | `opacity-50 cursor-not-allowed`, tooltip explains it is locked to the thread |
| instance unavailable but selectable | enabled, with the "not ready" tooltip |
| model has a disabled reason | the row is `disabled` but keeps pointer events so its reason shows |
| Favorites tab | the star is shown filled on every row, and the hover-reveal rule applies to it too (`favoriteStarOnHover`) |
| no provider at all | the composer shows a provider-unavailable control instead of the picker — see `panel-composer.md` |

## Interactions and keyboard

| key | effect |
| --- | --- |
| `Mod+Shift+M` | `modelPicker.toggle` (when not terminal focus) |
| `Mod+Shift+ArrowUp` | `modelPicker.previousProvider` (while open) |
| `Mod+Shift+ArrowDown` | `modelPicker.nextProvider` (while open) |
| `Mod+1` … `Mod+N` | jump to the Nth model row, **only** while the picker is open and on desktop; the same chords are thread jumps while it is closed |
| `ArrowRight` on the rail | moves focus to the search input |
| `ArrowLeft` in the search box, with an empty query | moves focus back to the rail, preferring the pressed (selected) button and otherwise the first enabled one |
| `Shift+Tab` in the search box | the same move to the rail |
| `ArrowRight` in the search box, caret at the end | picks the highlighted model if it is new, otherwise moves focus to the effort column |
| `Enter` in the search box | selects the highlighted row (also toggles a legacy or sub-provider section) |
| `Shift+click` / `Shift+Enter` on a model | the multi-select path (several models in one draft) |
| `Escape` in the search box | closes the picker |
| hover a truncated model name | sets `title` to the full name; nothing is set when it fits |
| click the star | toggles the favourite without selecting the row |

IME composition is handled explicitly: `isComposing` or keyCode 229 calls
`preventBaseUIHandler()` and stops propagation, so a composing keystroke never reaches
the combobox.

Selecting a model announces `Model: {name}` through the `model-picker` live region.

## Data

| RPC tag | used for |
| --- | --- |
| provider status snapshots (server config) | `instanceEntries`: `instanceId`, `displayName`, `driverKind`, `accentColor`, `acpRegistryAgentId`, `acpRegistryIconUrl`, `enabled`, `isAvailable`, `status`, `snapshot.message` |
| the provider model catalog | `models` per instance: `slug`, `name`, `subProvider`, `badge` (`"new"`), `isUnavailable` |
| workspace model scan | the `Searching project models...` state |
| `dispatchCommand` → thread/draft model selection | applying the pick |
| client settings | the favourites set, `effortDisplay` |

`getModelDisabledReason(instanceId, slug)` is passed in by the caller and decides
whether a row is disabled and what its tooltip says. `lockedProvider` and
`lockedContinuationGroupKey` come from the thread: a thread already running on one
provider locks the rest out.

## Checklist for a screenshot reviewer

1. The popup is at most 360px wide and 346px tall when floating; docked on a narrow
   viewport it is exactly 224px tall and full width.
2. The provider rail is 44px wide with a `muted/30` fill, 4px padding, 4px gaps, and no
   visible scrollbar even when it scrolls.
3. Rail buttons are square, 6px radius, with 24px provider logos; hover is
   `foreground/10`.
4. A 3×20px `primary` pill sits on the rail's right edge beside the selected provider
   and slides when the selection changes.
5. Favorites is the first rail item (a 20px filled star) with a 1px `border/70` rule
   under it.
6. The list panel is `muted/40` with a 1px `border/70` on its left edge when the rail
   is shown.
7. Model rows show a 16px provider logo, the model name truncated, a 14px check when
   selected, a sub-provider in 12px `muted-foreground/70`, and a right-aligned star.
8. The star is invisible until the row is hovered, highlighted or keyboard-focused —
   except on a coarse pointer, where it is always visible.
9. A favourite star is filled in `--warning`.
10. A `New` badge is 10px bold uppercase on `update/15` with an `update/35` border.
11. An unavailable model shows an outline `Unavailable` badge and the row is
      not-allowed but still shows its tooltip.
12. Typing in the search box must **not** change the popup's height.
13. Rail tooltips appear on the **left**, 8px out, vertically centred.
14. With one provider, the rail is gone and the list fills the popup.
15. On desktop, `Mod+1`…`Mod+9` chords appear as `Kbd` chips at the right of the first
      rows, and only while the picker is open.
16. A provider needing setup shows its status message (clamped to three lines) above a
      `Set up …` / `Open provider setup` inline link, in a block capped at 176px.
