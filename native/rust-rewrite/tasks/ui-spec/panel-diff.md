# panel-diff — the Changes / diff panel

Mounted as a right-panel surface (`panel-right-tabs.md`, surface kind `diff`),
and also used in `sheet`, `sidebar` and `embedded` modes. Tokens and primitives
are in `TOKENS-B.md`.

## Original files read

| File | Lines | What it gives |
| --- | --- | --- |
| `apps/web/src/components/DiffPanel.tsx` | 1934 | all of it: header, scope selection, body states, code view wiring |
| `apps/web/src/components/DiffPanelShell.tsx` | 116 | the frame, the header row, the loading skeletons |
| `apps/web/src/components/preview/RightPanelResizeHandle.tsx` | 36 | the file-tree resize handle (same component) |

Not laid out here, because each is its own component tree the port will meet
separately: `AnnotatableCodeView` (the diff renderer itself, a web component
wrapper), `FileExplorerPane` / `DiffFileTree` (see `panel-files.md`),
`DiffFilePathCopyButton`, `DiffFileStatus`, `DiffStatLabel`.

## Frame (`DiffPanelShell`)

`flex h-full min-w-0 flex-col bg-background`. In `inline` mode the panel is
`w-[42vw] min-w-[360px] max-w-[560px] shrink-0 border-l border-border`; in every
other mode `w-full`.

Note the difference from `panel-right-tabs.md`: this shell has its **own**
width, not the right panel's resizable one. When the diff is a tab inside the
right panel, the right panel's width wins and this shell's `42vw` applies to the
standalone (sheet/sidebar) presentations.

### Header row

`@container/diff-header flex items-center justify-between gap-2`, padding
`px-4` (`px-2` in `embedded` mode).

Two shapes:

- **Desktop drag region** (Electron, and the mode is not `sheet` or
  `embedded`): height `--workspace-topbar-height` (52px), `border-b
  border-border`, a drag region, with the window-controls-overlay inset as right
  padding.
- **Otherwise**: `h-10 min-h-10 shrink-0`, `border-b border-border/60`,
  `bg-background`, and `data-surface-subheader`. Inside an inline preview panel
  (`[data-preview-panel-mode=inline]`) it shrinks to **28px** (`h-7 min-h-7`),
  gains `mb-3`, and its bottom border goes transparent — so as a right-panel tab
  the diff header is a compact 28px strip under the 52px tab bar.

The whole left group and the whole right group are `[-webkit-app-region:no-drag]`.

### Skeletons

`DiffPanelLoadingState({ label })` — `role="status" aria-live="polite"` with the
label as `aria-label` and again as an `sr-only` span. It renders: one medium
file-header skeleton, a 24px hunk-separator row (two `h-px bg-border/40` rules
with a 10px × 96px pill between them), three code-line skeletons at
`space-y-2 px-3 py-2`, then a short and a long file-header skeleton.

`DiffFileHeaderSkeleton({ titleWidth })` — `h-8 px-2 pr-3 gap-2`: a 20px box
holding a 10px square, a 20px square, then a pill of `h-3` and width
`2/5 max-w-52` (short), `1/2 max-w-64` (medium) or `3/5 max-w-72` (long), then
`ml-auto` two `h-3 w-5` pills.

Code-line skeleton: `gap-3`, a `h-2.5 w-5` pill then a `h-2.5` pill of width
`3/5`, `2/3` or `4/5`.

## Header, left group

`@container/diff-refs flex min-w-0 flex-1 items-center gap-3`.

### 1. Scope menu (always)

`Button size="xs" variant="secondary"`, `max-w-full`, with the scope label
truncated and a 14px `ChevronDownIcon` at 70% opacity. `aria-label` **Diff
scope: `<label>`**. It is the panel's `data-workspace-focus-default`.

Scope labels:

| Selection | Label |
| --- | --- |
| a commit | the commit subject, else **Commit `<7-char sha>`** |
| uncommitted | **"Uncommitted"** |
| branch changes | **"Changes"** |
| a turn | **Turn `<n>`** |
| the latest turn | **"Latest turn"** |
| a tool call | **"Tool call"** |

When a commit is selected its 7-character sha follows the trigger in
`font-mono text-xs text-muted-foreground underline underline-offset-4`; it is a
link to the host's commit page when there is one, with the full URL as its
tooltip, and the gap in the right-hand control group collapses to 0 to make room.

Menu (aligned `start`), as one radio group plus two submenus:

1. **Changes** — hidden when the panel is in turn-diffs-only mode.
2. **Uncommitted** — likewise.
3. **Latest turn**.
4. Submenu **Turn** (only when there are turn summaries): one radio item per
   turn, **Turn `<n>`**, with the turn's completion time right-aligned in
   `text-xs tabular-nums text-muted-foreground`, formatted by the user's
   timestamp-format setting.
5. Submenu **Commits** (hidden in turn-diffs-only mode), `max-h-80 max-w-96`.
   Each row is a radio item with the commit subject truncated and the relative
   commit time right-aligned in `text-xs tabular-nums text-muted-foreground`,
   with the subject as a right-side tooltip (`max-w-80`), plus a separate menu
   item on the right holding the 7-character sha as a link (`aria-label`
   **Open commit `<sha>`**) or, with no URL, the sha as plain text at `px-2`.
   The selected commit's row is tinted `bg-foreground/[0.08]`; hover,
   highlight and focus-visible all use `bg-accent`, and the inner item's own
   checked/highlighted backgrounds are suppressed so the row paints one
   background.

   Footer item, disabled, one of:
   - the commits query's error text;
   - **"Checking file access..."** while file access is being probed;
   - the file-access error, else **"This connection cannot read local diffs."**;
   - **"Loading commits..."**;
   - **"No commits on this branch."**;
   - **Showing latest `<n>` commits** when the list was truncated.

   Opening the submenu snapshots the list it opened with — rows must not move
   under the pointer — and refreshes in the background for next time.

### 2. Repository menu (git selections with more than zero repositories)

`Button size="xs" variant="ghost-muted"`, `min-w-14 max-w-48 shrink`,
`aria-label` **Repository: `<name>`**. Content `max-h-80 max-w-72`. Radio items:
the thread folder (named by the project title, else **"Project folder"**) when
that folder is itself a repository, then one per repository the thread changed.

### 3. Repository-section menu (when the selection has sections)

Same button shape, `aria-label` **Repository: `<name>`** with **"All
repositories"** as the fallback. Radio items: **All repositories**, then one per
section showing the section name and, when the relative path differs from the
name, that path right-aligned in `text-xs text-muted-foreground`.

### 4. Comparison refs (when a branch base can be chosen)

A `flex items-center gap-2 overflow-hidden text-xs text-muted-foreground` group
with `aria-label` **Comparing `<head>` against `<base>`**.

- Wide (`@diff-refs` above 20rem): the head ref truncated at `max-w-48`, then a
  14px `ArrowRightIcon` at 70% opacity, with tooltip `<head> → <base>`. Its
  minimum width is `min(3rem, calc(100% - 2.75rem))`, so it yields before the
  base ref does.
- Narrow (`@max-[20rem]/diff-refs`): the head and arrow are hidden and the word
  **"vs"** stands in, carrying the same `<head> → <base>` tooltip. The target
  stays readable because it is the thing being chosen; the head is the thread's
  own branch.
- Then a `Combobox` trigger, `Button variant="ghost-muted" size="xs"`,
  `min-w-9 max-w-48 shrink-0`, `aria-label` **Change comparison target.
  Currently `<base>`**, showing the base ref truncated with the 14px chevron.

Combobox popup: `w-72 max-w-[calc(100vw-1rem)]`, aligned `start`.

- Search input, placeholder **"Search refs..."**. Clearing happens on close.
- A column-header row: `grid grid-cols-[1rem_minmax(0,1fr)] gap-2
  border-b border-border/70 ps-3 pe-6.5 pt-2 pb-1.5 font-medium text-3xs
  text-muted-foreground uppercase tracking-wide`, with an empty 16px cell then
  an inner `grid-cols-[minmax(0,1fr)_2rem]` holding **"Branch"** and, right
  aligned, **"Remote"**.
- Empty: **"No matching refs."**
- List, `max-h-64`, with the first item **"Automatic"** (compare against the
  default base ref), then one item per ref: the label truncated, and in the
  32px right column either
  - a `Switch` (thumb size 12px) when the ref exists both locally and remotely,
    `aria-label` **Use remote version of `<ref>`**, on means the remote ref —
    its click and pointer-down are stopped so toggling does not select the row;
    or
  - a 12px `CheckIcon` in `--muted-foreground` with `aria-label` and tooltip
    **"Remote only"**; or
  - nothing, for a local-only ref.

## Header, right group

`flex shrink-0 items-center gap-1` (gap 0 when a commit sha is shown). The
diff-stat label and the layout toggle group are both hidden below a 30rem
header container when repository sections exist, because two pickers leave no
room and a split view cannot fit there anyway.

| Control | Shape | Label(s) |
| --- | --- | --- |
| diff stat | `DiffStatLabel` inline, `mr-1 text-2xs` | additions / deletions |
| refresh | `icon-sm ghost` with the spinning `RefreshIcon` | `aria-label` **"Refresh diff"** / **"Refreshing diff"**, tooltip **"Refresh diff"** / **"Refreshing diff…"** |
| collapse all | `icon-sm ghost`, 14px `ChevronsDownUpIcon` or `ChevronsUpDownIcon` | **"Collapse all files"** / **"Expand all files"** |
| layout | `ToggleGroup variant="segmented"`, `aria-label` **"Diff layout"**, two toggles with 14px `Rows3Icon` and `Columns2Icon` | **"Stacked diff view"**, **"Split diff view"** |
| word wrap | `Toggle variant="ghost" size="sm"`, 14px `TextWrapIcon` | `aria-label` **"Enable diff line wrapping"** / **"Disable diff line wrapping"**, tooltip **"Enable line wrapping"** / **"Disable line wrapping"** |
| whitespace | `Toggle variant="ghost" size="sm"`, 14px `PilcrowIcon` | **"Hide whitespace changes"** / **"Show whitespace changes"** |
| test files | `Toggle variant="ghost" size="sm"`, 14px `FlaskConicalOffIcon`, only when the selection has test files | `aria-label` **"Hide test files"**; tooltip **"Hide test files"**, or **Show `<n>` hidden test file(s)** while pressed |
| file tree | `Toggle variant="ghost" size="sm"`, 14px `FolderTreeIcon`, only when there are files | **"Show file tree"** / **"Hide file tree"** |

Refresh and collapse-all appear only when they apply (a refreshable git diff;
at least one file).

The layout and whitespace toggles write the user's client settings
(`diffLayout`, `diffIgnoreWhitespace`); word wrap has a session-local override
on top of the `wordWrap` setting; whitespace has a session store that overrides
the setting; the file tree is `localStorage` key **`t3code.diffFileTreeOpen`**;
the file tree's width is **`t3code:diff-file-tree-width`** with a default
fraction of 0.4.

## Body states

In precedence order:

1. **No thread** — centred `px-5 text-center text-xs text-muted-foreground/70`:
   **"Select a thread to inspect turn diffs."**
2. **Not a git repository** (and no repository changes, and no tool-call
   selection): **"Turn diffs are unavailable because this project is not a git
   repository."**
3. **A turn is selected but there are no turn summaries**: **"No completed turns
   yet."**
4. **No file access on a git selection**: the loading state labelled
   **"Checking file access..."** while the probe is in flight, otherwise the
   centred file-access error, else **"This connection cannot read local
   diffs."**
5. Otherwise the diff column, which stacks up to three notices and then one of
   six bodies.

### Notices

Each is `shrink-0 border-b border-border/70 bg-muted/40 px-3 py-1.5 text-2xs
text-muted-foreground`:

- incomplete preview: **"Showing tracked changes. Checking untracked files..."**
  or, when the patch errored, **"Showing tracked changes. Untracked changes
  could not be loaded. Refresh to retry."**
- truncated preview: **"This preview exceeds the size limit. Changes shown are
  incomplete. Totals include all changes."** for a git selection with files and
  a complete preview, else **"This preview exceeds the size limit. Changes shown
  are incomplete."**
- omitted tool-call files: **This tool call changed `<recorded>` files. The
  recorded patch omits `<omitted>` of them.**

A patch error with nothing renderable also shows, at `px-3`,
`mb-2 text-2xs text-error/80` with the error text.

### Bodies

1. **Recorded content without a diff** (a tool-call preview with content and no
   renderable patch): `min-h-0 flex-1 space-y-3 overflow-auto p-3 text-xs` —
   the sentence **"The provider recorded file content without a diff."** in
   `--muted-foreground`, then per entry its label in `--muted-foreground` and a
   `pre` in `font-mono text-2xs`, word-wrapped when wrap is on, showing the text
   or **"Empty content."** when it is empty.
2. **Loading** — `DiffPanelLoadingState` with one of: **"Loading tool call
   diff..."**, **"Loading checkpoint diff..."**, **"Loading uncommitted
   changes..."**, **"Loading commit..."**, **"Loading changes..."**, chosen in
   that order of specificity.
3. **Nothing to show** — centred `text-xs text-muted-foreground/70`: **"No net
   changes in this selection."** when the selection nets out, else **"No patch
   available for this selection."**
4. **Everything hidden by the test-file filter** — centred, wrapping, `gap-2`:
   **`<n>` test file(s) hidden** plus an inline button **"Show test files"**.
5. **Files** — `flex min-h-0 flex-1 overflow-hidden`: the code view filling the
   width, and, when the file tree is open, a `FileExplorerPane` on the right
   (resizable, 0.4 default fraction, resize label **"Resize Changes files"**)
   holding `DiffFileTree` with `aria-label` **`<section>` files**.
6. **Raw patch fallback** — `min-h-0 flex-1 overflow-auto p-2`: the reason in
   `text-2xs text-muted-foreground/75`, then the patch in a `pre` with
   `max-h-[72vh] rounded-md border border-border/70 bg-background/70 p-3
   font-mono text-2xs leading-relaxed text-muted-foreground/90`, wrapped when
   wrap is on.

### Code view options

Passed to `AnnotatableCodeView`: `diffStyle` `split` or `unified` from the
layout toggle, `lineDiffType: "none"`, `overflow` `wrap` or `scroll` from the
wrap toggle, the diff theme name for the resolved appearance, sticky headers
on. When the source is lazy, the per-file addition and deletion counts the
renderer would draw are hidden by injected CSS and replaced with the panel's
own `DiffStatLabel`, so a count never shows before its file's stats arrive.

**File header prefix** — `DiffFileCollapseToggle`: `Button size="icon-micro"
variant="ghost" -ms-0.5`, `aria-expanded`, `aria-label` **Expand `<path>`** /
**Collapse `<path>`**, tooltip **"Expand diff"** / **"Collapse diff"**, 16px
`ChevronRightIcon` (collapsed) or `ChevronDownIcon` in
`--muted-foreground/80`. For a file whose content is still pending and not
collapsed, the toggle doubles as the lazy-load trigger: an intersection
observer with `rootMargin: 600px` requests the file as it comes near the
viewport.

**File header suffix** — the path copy button (marked `data-diff-copy-path`),
then, once the file has a stat, a status chip carrying its error and truncation
state with a retry.

Clicks inside the code view are read from the composed path in a capturing
handler: a click on a file header's open target opens the file, a click on its
toggle target collapses it. A right-click resolves the `data-title` element's
text as the file path and opens the shared file context menu, scoped to the
repository the file belongs to (or to the workspace root with the diff's
repository root as a fallback).

## Data

| Source | Input | Used for |
| --- | --- | --- |
| `vcs.status` | `{ cwd }` | whether the folder is a repo, the working-tree root, the status revision that keys the diff read |
| `review.diffPreview` | the branch/commit/unstaged selection | the patch itself; read under the workspace mutation id, so every mutation refetches, and under the status revision |
| `review.branchCommits` | `{ cwd, baseRef? }` | the Commits submenu |
| `review.diffFileContents` | per file | lazy per-file contents |
| `vcs.listRefs` | `{ cwd, refKind: "local" \| "remote", includeMatchingRemoteRefs: true, query?, limit: 100 }` | the base-ref combobox, two reads merged into one choice list |
| `filesystem.taskFolder` | `{ worktreePath }` | the repository sections of a worktree thread |
| `filesystem.listFolders` | `{ projectId }` | the repository sections of a folder thread |
| `server.configValue` | — | the available editors, for "open in editor" |

The panel stays mounted while hidden, so reads that cost anything are gated on
`visible`; a mutation made while hidden is already reflected when it shows.
Unchanged repositories are listed too, because work done outside a turn only
appears in those scopes.

## Screenshot-review checklist

1. As a right-panel tab the diff header is a 28px strip with a transparent
   bottom border and 12px of space beneath it, under the 52px tab bar.
2. Standalone, the header is 40px with a `--border/60` bottom border; on desktop
   outside sheet/embedded it is 52px with a full border and is draggable.
3. Scope button is `xs secondary`; the repository and ref pickers are `xs
   ghost-muted`; all three truncate rather than wrap.
4. With a commit selected, the 7-char sha sits beside the scope button in mono,
   underlined when it links out, and the right-hand control gap closes.
5. Narrow the panel below 20rem of ref container: head ref and arrow give way to
   **vs**, and the base ref stays readable.
6. Narrow below 30rem of header container with repository sections present: the
   diff stat and the layout toggle group disappear.
7. The layout toggle group is the `segmented` variant — a strip, not two loose
   buttons.
8. Each notice is a full-width `--muted/40` bar with a `--border/70` bottom
   border at `text-2xs`.
9. Loading state: one medium file header, a separator row, three code lines,
   then a short and a long file header — and nothing animates into a layout
   shift when the real diff lands.
10. The file-tree pane opens on the **right** of the code view at 40% width with
    its own resize handle.
11. Collapse toggles are 16px chevrons in `--muted-foreground/80` at the left of
    each file header, flush with the header's own left padding (`-ms-0.5`).
12. Test-file filter: the toggle shows pressed, and with everything filtered the
    body reads "`<n>` test files hidden" with a "Show test files" inline button.
13. Raw patch fallback: a bordered `--background/70` block capped at 72vh.
14. Split layout at the panel's minimum width (360px) still renders two columns
    without horizontal overflow of the panel itself.
