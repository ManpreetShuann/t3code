# overlay-command-palette — the command palette

Read `_TOKENS.md` first for the scale, radii and colour tokens.

## Files read

- `apps/web/src/components/CommandPalette.tsx` (3498) — state machine and every item
- `apps/web/src/components/CommandPalette.logic.ts` — modes, placeholders, root groups,
  browse filtering
- `apps/web/src/components/CommandPaletteContent.tsx` (128) — the shell
- `apps/web/src/components/CommandPaletteResults.tsx` (318) — the virtualized list
- `apps/web/src/components/CommandPaletteThreadItems.tsx` (291),
  `CommandPaletteProjectItems.tsx` (140), `CommandPaletteThreadActions.tsx` (109),
  `CommandPaletteSettingsItems.tsx` (52), `CommandPaletteThemeItems.tsx` (176),
  `CommandPalettePortForwardItems.tsx` (209), `CommandPaletteAddProject.tsx` (181)
- `apps/web/src/components/CommandPalette.drag.ts` — dragging a thread out of a row
- `apps/web/src/components/ui/command.tsx` — `Command*` primitives
- `apps/web/src/components/ui/dialog-styles.ts` — the shared dialog classes
- `apps/web/src/components/ui/picker-row-content.tsx` — the row grid
- `apps/web/src/index.css:119-120` — `--command-shell-inset`, `--command-content-inset`
- `packages/shared/src/keybindings.ts:90` — `commandPalette.toggle`

## Route path

Not a route. Mounted by `appShell` in `__root.tsx` as
`CommandPalette > AppSidebarLayout > Outlet` (see `root.md`), so it wraps the whole
shell and is always available.

## Geometry

```
CommandDialogBackdrop
  dialog-backdrop  fixed inset-0 z-50 transition-all duration-200
  entering/leaving: opacity-0
  (dialog-backdrop = background color-mix(in srgb, var(--background) 60%, transparent)
   with backdrop-filter blur(4px); dark raises the mix to 64%)

CommandDialogViewport
  pointer-events-none fixed inset-0 z-50 flex flex-col items-center px-4
  [-webkit-app-region:no-drag]
  padding-top    = max(16px, 4vh, var(--command-titlebar-height) + 8px)
  padding-bottom = max(16px, 4vh)
  at ≥640px:
  padding-top    = max(min(25vh, 90vh − 26.25rem), 10vh,
                       var(--command-titlebar-height) + 8px)
  padding-bottom = 10vh
  --command-titlebar-height comes from the native titlebar height, so a short
  desktop window cannot put the search field under the window controls.

CommandDialogPopup  data-slot="command-dialog-popup"
  dialog-glass  rounded-2xl (16px) border
  pointer-events-auto max-h-105 (420px) max-w-xl (576px) text-foreground
  -translate-y-[calc(1.25rem * var(--nested-dialogs))]
  scale-[calc(1 - 0.1 * var(--nested-dialogs))]
  opacity-[calc(1 - 0.1 * var(--nested-dialogs))]
  transition-[scale,opacity,translate] duration-200 ease-in-out
  entering/leaving: scale-98 opacity-0
  nested entering/leaving: translate-y-8
  initialFocus: the first `input:not(:disabled):not([aria-hidden=true])` inside, else
  the popup itself — the first tabbable can be an input addon such as a Back button.
```

`dialog-glass` is `background: color-mix(in srgb, var(--background) var(--glass-opacity),
transparent)` (80%) with `blur(var(--glass-blur))` (12px) and
`saturate(var(--glass-saturation))` (1.14), border
`color-mix(in srgb, var(--contrast-foreground) 10%, transparent)` and
`box-shadow: 0 24px 64px -24px rgb(0 0 0 / 65%)`; dark uses a white 8% border and
`inset 0 1px rgb(255 255 255 / 4%), 0 24px 72px -20px rgb(0 0 0 / 90%)`. Without
backdrop-filter support the fill falls back to opaque `--popover`.

`--command-shell-inset` is `0.5rem` (8px) and `--command-content-inset` is `1rem`
(16px).

## Component tree

```
div.contents
└ Command (Autocomplete, inline, open, autoHighlight="always", keepHighlight)
     aria-label "Command palette"
  ├ div relative
  │ ├ CommandInput
  │ │   wrapper: px-[var(--command-shell-inset)] (8px) py-1.5 (6px)
  │ │   AutocompleteInput size="lg", transparent border and background, no shadow,
  │ │     placeholder in text-placeholder, no focus ring
  │ │   inner input padding-start: 36px, and
  │ │     calc(var(--command-shell-inset) + 1.5rem) = 32px at ≥640px
  │ │   startAddon: SearchIcon translate-x-0.5 text-icon-muted
  │ │     — replaced by an ArrowLeftIcon **Back button** in a submenu,
  │ │       a FolderPlusIcon while browsing with no workspace folder,
  │ │       a FolderIcon while browsing with one
  │ └ inputAccessory (the submit button in the project flows)
  ├ CommandPanel
  │   relative min-h-0 overflow-hidden rounded-t-xl (12px)
  │   rounded-b-2xl (16px) only when no footer follows
  │   bg-transparent [touch-action:pan-y]; its scrollbar gets mt-2
  │   size: "list" (default) → flex max-h-[min(28rem,70vh)] min-h-0 flex-col
  │         "tall-list"      → max-h-[min(34rem,76vh)]
  │         "fill"           → flex min-h-0 flex-1 flex-col
  │ ├ [new project] NewProjectSummary
  │ ├ [clone confirm] RemoteRepositorySummary
  │ ├ [workspace folder error] div role="alert" px-4 py-3 text-sm text-destructive
  │ ├ [browse access error] div role="alert" px-4 py-3 text-sm text-muted-foreground
  │ ├ [browse pending] div role="status" px-4 py-3 text-sm text-muted-foreground
  │ │     "Loading folders..."
  │ └ CommandPaletteVirtualizedResults
  └ CommandFooter
      relative flex items-center justify-between gap-2
      rounded-b-[calc(var(--radius-2xl) - 1px)] = 15px
      border-t border-foreground/[0.07]  bg-foreground/[0.025]
      px-[var(--command-content-inset)] (16px) py-2.5 (10px)
      font-medium text-sm text-muted-foreground
      Kbd inside: bg-foreground/[0.08] text-foreground ring-0, sans font
      max-sm: flex-col items-start
    ├ div flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1.5
    │ ├ KbdGroup: ↑ ↓ + "Navigate"
    │ ├ [footerActionLabel] KbdGroup: Enter + that label
    │ ├ [submenu] KbdGroup: Backspace + "Back"
    │ └ KbdGroup: Esc + escapeLabel ?? "Close"
    └ footerTrailing
```

The whole content is keyed on
`` `${viewStack.length}-${browseGeneration}-${isBrowsing}-${newProjectFlow ? "new-project" : addProjectCloneFlow?.step ?? "none"}` ``,
so swapping views remounts it. Because a replaced view mounts with focus on the body,
`claimFocusInOpenDialog` re-claims focus (to the input, or to the dialog when the input
is disabled) — otherwise typing would reach the composer behind the modal. A
`pendingSelectionRef` carries the caret across that remount and is restored only when
the input's value still matches.

### The result list

```
CommandListVirtualized
└ LegendList<CommandPaletteRow>
     keyExtractor = row.key ; getItemType = row.kind
     estimatedItemSize 40 ; drawDistance 400 ; initialScrollOffset 0
     style={{ paddingTop: 8, paddingBottom: 8 }}      ← inline, not a class:
         Legend counts style padding in its size, end state and row positions
     contentContainerClassName "px-2"
     className "min-h-0 scroll-py-6 overflow-x-hidden overscroll-y-contain
                [&::-webkit-scrollbar-track]:my-2" + the scroll-fade class
```

Row kinds:

| kind | rendering |
| --- | --- |
| `label` | `CommandListHeading`, wrapped in `pt-1.5` (6px) unless it is the first row |
| item, `itemIndex === null` | `DisabledCommandPaletteResultRow`: `flex min-h-8 (32px) select-none items-center gap-2 rounded-sm (4px) px-2 py-1.5 text-base opacity-64 sm:min-h-7 (28px) sm:text-sm` |
| item | `CommandPaletteResultRow` → `CommandItem` |

`CommandItem` is `rounded-lg` (8px) `py-1.5` (6px) with
`data-selected:bg-foreground/[0.06]`, `data-highlighted:bg-foreground/[0.09]
data-highlighted:text-foreground`, and both together the same as highlighted. When the
row passes `active`, every one of those is neutralised and the row is forced to
`bg-accent! text-accent-foreground!` — the palette drives its own highlight from
`highlightedItemValue` rather than letting the combobox do it.

Row contents, left to right:

```
PickerRowContent variant="palette"
  grid min-w-0 flex-1 grid-cols-[auto_minmax(0,1fr)] items-center, gap-x-2 with an icon
  ├ icon cell: span flex min-h-5 (20px) items-center
  └ col-start-2: span flex min-w-0 items-center gap-1.5 text-sm text-foreground
       titleLeadingContent, then the title in `truncate` with a resolved `dir`
  └ description, when present: span col-start-2 flex min-w-0 flex-col
       a thread content match → ThreadSearchMatchExcerpt
       a match hint          → SearchMatchHintLine
       otherwise             → span min-w-0 text-muted-foreground/70 text-xs
then
├ item.titleTrailingContent
├ [project pin] ProjectPinButton with the `thread.pin` shortcut label
├ [timestamp] span min-w-12 (48px) shrink-0 text-right text-xs tabular-nums
│                 text-muted-foreground/70
├ [shortcut] CommandShortcut: kbd ms-auto font-medium font-sans
│                 text-secondary-label text-xs tracking-widest
└ [submenu] ChevronRightIcon -me-0.5 ms-auto size-4 shrink-0 text-muted-foreground/70
```

A thread row also shows `ThreadRowContext` — the project title and environment label
joined with ` · `, in `max-w-[45%] shrink-0 truncate text-muted-foreground/70 text-xs`
— but only when it has a content match or match hint instead of a plain description,
and only for the parts that are not already repeated in the hint.

Empty state: `div py-10 (40px) text-center text-sm text-muted-foreground` with the
caller's message, else `No matching actions.` in actions-only mode, else
`No matching commands, projects, or threads.`

## Modes

`getCommandPaletteMode` gives four modes from (is there a pushed view?) × (is the query
a filesystem browse?):

| mode | placeholder |
| --- | --- |
| `root` | `Search commands, projects, and threads...` |
| `root-browse` | `Enter project path (e.g. ~/projects/my-app)` |
| `submenu` | `Search...` |
| `submenu-browse` | `Enter path (e.g. ~/projects/my-app)` |

Two flows override the placeholder entirely: picking a workspace folder gives
`Choose a workspace folder`, and the new-project flow gives `Project name`. The remote
clone flow supplies its own (`remoteProjectInputPlaceholder`).

A query beginning with `>` switches to **actions only** (`isActionsOnly`), which also
changes the empty-state text.

`autoHighlight` is `"always"` except while browsing, in the remote clone flow, or in
the new-project flow — there the first row is not pre-selected, so `Enter` submits the
typed text rather than opening a row.

Input end padding is set so the inline submit button never covers the text:
`pe-38` (152px) with a highlighted new-project item or a workspace folder,
`pe-32` (128px) in the repository or new-project step, and a computed class while
browsing.

## Visible strings (verbatim)

Shell and footer: `Command palette` (the `aria-label`), `Navigate`, `Back`, `Close`,
`Select`, `Create`, `Toggle`, `Continue`, `Open in {app}`, `Searching messages…`.

Group labels: `Actions`, `Recent Threads`, `Projects`, `Environments`, `Sources`,
`Options`, `Select where to clone`.

Root actions and submenu items (every string verbatim):

| string |
| --- |
| `New thread in {project}` · `New thread in...` · `New thread without a project` |
| `Find in current thread` · `Find on page in browser` · `Go to file` · `Search project contents` |
| `Open pull requests` · `Open issues` · `Show linked items` · `Link pull request to thread` |
| `Open settings` · `Open usage` · `Open workflows` · `Project settings` |
| `Change theme` · `Change appearance` · `Toggle theme editor` · `For dark mode` · `For light mode` · `Light` · `Dark` · `System` |
| `Focus Next Workspace Area` · `Focus Previous Workspace Area` |
| `Copy thread` · `Copy PR link` · `Copy prompt link` · `Copy prompt link with repo and model` |
| `Share with guest` · `Pin project` · `Unpin project` |
| `Restart agent session` · `Agent session will restart` · `Your next message restarts the agent. This conversation is kept.` |
| `Triage an issue` · `An agent investigates a T3 Code problem and helps file an issue` |
| `Use T3 Code in another app (MCP)` |
| `Add project` · `Add existing project` · `New project` · `Add` · `Connect an environment` |
| `Browse a folder on disk` · `Local folder` · `File picker` · `Open WSL folder` · `Use folder` |
| `Clone from a remote URL` · `Clone` · `Cloning` · `Git URL` · `Lookup` · `{source} repository` · `Clone {source} {hint}` |
| `Start a new Git repository from a name` · `Create & Add` · `Create & Clone` · `Create (​{shortcut})` · `Creating` |
| `Create private repository` · `Create private repository on {host}` · `Your {host} account` |
| `Open a folder or clone a repository` · `This device` · `No project` |
| `Working` · `Saving…` |

Empty-state and hint messages:

| string | when |
| --- | --- |
| `Loading folders...` | the first browse read is in flight |
| `Enter a Git clone URL and press Enter to continue.` | clone step `repository`, URL source |
| `Enter a repository path and press Enter to look it up.` | clone step `repository`, path source |
| `Choose a destination path and press Enter to clone.` | clone step `confirm` |
| `Relative paths require an active project.` | a relative browse path with no active project |
| `Press Enter to create this folder and add it as a project.` | the typed path does not exist yet |
| `Searching thread messages…` | message search in flight |
| `Couldn't search thread messages.` | message search failed |
| `Choose a folder in the environment the repository is cloned into.` | clone destination hint |
| `Choose a folder on the thread's machine.` | workspace-folder hint |

Errors and failures:

| string |
| --- |
| `{environment} is not connected.` · `The selected environment is not connected.` · `Environment unavailable` |
| `No connected environment can add a project` · `Cannot add project` · `Failed to add project` |
| `This connection cannot add projects.` · `This connection cannot browse host folders.` · `This connection cannot change threads.` |
| `This connection needs permission to write source control and add projects.` |
| `Clone failed` · `Clone unavailable` · `Repository lookup failed` · `Repository name incomplete` |
| `Could not add WSL project` · `Start the matching WSL backend, then choose the folder again.` |
| `Windows-style paths are only supported on Windows.` |
| `Failed to open project` · `Failed to unarchive project` · `Project folder updated` · `Thread workspace updated` · `Could not change the workspace.` |
| `Thread search is unavailable on this server.` · `Update the server to enable it.` |
| `Open Settings -> Source control & issues to configure this provider.` (an ASCII `->`) |
| `Unable to run command` · `An error occurred.` · `An unexpected error occurred.` · `Couldn't save theme selection` · `Try again.` |
| `Settings · {section}` (a settings row's description) |

## States

| state | rendering |
| --- | --- |
| root | Actions group, then Recent Threads; each group only when non-empty |
| actions only (`>` prefix) | action items alone, with the `No matching actions.` empty state |
| submenu | the input's start addon becomes a Back button; the footer gains the `Backspace Back` hint |
| browsing a path | the addon becomes a folder icon, the list shows directory entries, and a non-existent path offers to create it |
| message search pending | `Searching messages…` is put in the **footer**, not the list, so the list keeps its height while results may still arrive below it |
| new project | a `NewProjectSummary` block above the list, no auto-highlight, and the footer action reads `Create` / `Toggle` / `Select` by what is highlighted |
| clone confirm | a `RemoteRepositorySummary` block above the list |
| row disabled | `opacity-64`, `select-none`, no hover |
| row active | forced `bg-accent! text-accent-foreground!` |
| nested dialog open | the palette scales to `1 − 0.1n`, fades to `1 − 0.1n` and lifts by `1.25rem × n` |

A thread row can be **dragged out**: `onPointerDown` calls `startPaletteThreadDrag`
with the thread ref and its search title (falling back to the literal `"Thread"`), so a
thread can be dropped onto the sidebar or the composer. `onMouseDown` is prevented so
the drag does not move focus.

## Interactions and keyboard

| key | effect |
| --- | --- |
| `Mod+K` | `commandPalette.toggle` (when not terminal focus) |
| `↑` / `↓` | move the highlight; keyboard moves also scroll the row into view (`scrollCommandPaletteRowIntoView`, with a special case for index 0) |
| `Enter` | run the highlighted item, or submit the typed value in the browse / project flows |
| `Backspace` | pop a view when in a submenu |
| `Escape` | close, or step back out of a flow |
| click a row | run it |
| drag a thread row | starts a thread drag |

A highlight change with reason `"none"` is ignored while `highlightClearedRef` is set,
so re-rendering does not resurrect a cleared highlight.

Open popups (menu, select, popover, combobox) are closed when the palette opens
(`CloseOpenPopups`), and `finalFocus` is resolved so closing returns focus where it
came from.

## Data

| RPC tag | used for |
| --- | --- |
| `searchThreads` | the thread rows (titles) |
| `searchThread` / `searchThreadStream` | message-content matches inside threads |
| `getThreadTitles` | recent-thread labels |
| `dispatchCommand` | every action that writes (pin, share, restart session, workspace change, add project) |
| `launchThread` | the new-thread actions |
| filesystem browse (host) | `FilesystemBrowseEntry` lists while browsing |
| source-control repository lookup | the clone flow's repository resolution |
| `getThreadProjection` | thread actions that need the current projection |

Fields read per thread row: `threadRef`, `title`, `searchTitle`, `projectTitle`,
`environmentLabel`, the timestamp, the content match and match hint. Project rows read
the project title, pinned state and workspace root. Scopes checked:
`AuthSourceControlWriteScope` and `AuthOrchestrationOperateScope` for the clone
destination's environment, plus the host-browse scope.

## Checklist for a screenshot reviewer

1. The popup is at most 576px wide and 420px tall, 16px radius, glass-filled over a
   blurred 60% backdrop.
2. On a tall window the popup starts at `min(25vh, 90vh − 420px)` from the top, never
   under the native window controls.
3. The search row is 8px inset with a 6px vertical pad; the magnifier sits left and the
   text begins 36px in (32px at ≥640px).
4. The list has 8px of padding top and bottom and 8px at each side, with 40px-tall rows
   by default.
5. Group headings have 6px of space above them — except the first, which has none.
6. The highlighted row is `accent` with `accent-foreground` text, overriding the
   combobox's own subtler 6%/9% fills.
7. A submenu row ends with a 16px muted chevron hard right; a row with a shortcut shows
   it as wide-tracked 12px `secondary-label` text.
8. A thread row's second line is either a search excerpt or a 12px
   `muted-foreground/70` description, and the project/environment context sits right,
   capped at 45% of the row.
9. A timestamp column is 48px wide, right-aligned, tabular.
10. The footer is a 1px `foreground/7%` top border over a `foreground/2.5%` fill, 16px
    inset, 10px tall padding, with `↑ ↓ Navigate`, optionally `Enter {action}`,
    optionally `Backspace Back`, and `Esc Close`; `Kbd` chips are `foreground/8%` with
    no ring.
11. Entering a submenu swaps the magnifier for a back arrow and adds the `Backspace
    Back` hint; focus stays in the input.
12. Typing `>` switches the empty state to `No matching actions.`
13. While a message search runs, `Searching messages…` appears in the footer and the
    list height does **not** change.
14. Typing a path shows folder rows with a folder icon in the search field; a path that
    does not exist shows `Press Enter to create this folder and add it as a project.`
15. Opening a nested dialog shrinks and lifts the palette rather than hiding it.
16. On a narrow viewport the footer stacks its hint row above the trailing action.
