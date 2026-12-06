# panel-files — the Files surface (explorer + file preview)

Mounted as a right-panel surface (`panel-right-tabs.md`): surface kind `files`
shows the explorer alone, surface kind `file` shows one file with the explorer
beside it. The same components serve the thread's file sheet and the embedded
presentations. Tokens and primitives are in `TOKENS-B.md`.

## Original files read

| File | Lines | What it gives |
| --- | --- | --- |
| `apps/web/src/components/files/FilePreviewPanel.tsx` | 2209 | the surface: subheader, notices, the preview-kind switch, the explorer column |
| `apps/web/src/components/files/FileBrowserPanel.tsx` | 778 | the tree column: refresh, search, expand-all, the row context menu |
| `apps/web/src/components/files/FileExplorerPane.tsx` | 116 | the resizable explorer column |
| `apps/web/src/components/files/FileBreadcrumbs.tsx` | 356 | the path bar and its folder menus |
| `apps/web/src/components/files/fileSurfaceChrome.tsx` | 181 | the shared subheader class, actions, notices, loading and failure states |

Each concrete preview is its own component and is **not** laid out here; this
spec names which one is chosen and what chrome surrounds it. The list, all under
`apps/web/src/components/files/`: `AttachmentFilePreview`, `PreviewImage` /
`PreviewImageContent`, `InlineAudioPreview` / `AudioPreview`,
`BrowserDocumentFrame`, `LargeTextViewer` / `LargeFilePreview`,
`OfficeFilePreview` / `OfficeViewer` / `OpenXmlOfficeViewer`, `PdfViewer` /
`DocumentPages`, `EpubViewer`, `FontFilePreview` / `FontViewer`,
`BinaryFilePreview` / `BinaryViewer`, `NotebookPreview`,
`DelimitedTablePreview` / `VirtualTablePreview`, `MermaidFilePreview`,
`FileMarkdownPreview` / `ChunkedMarkdown`, `ReadOnlySourcePreview`,
`FilePasswordPrompt`. See the **Gaps** section.

## Shared chrome (`fileSurfaceChrome.tsx`)

**`FILE_SURFACE_SUBHEADER_CLASS`** — `flex h-10 min-h-10 shrink-0 items-center
gap-2 border-b border-border/60 bg-background px-3`. Inside an inline preview
panel (`[data-preview-panel-mode=inline]`) it becomes **28px**
(`h-7 min-h-7`), gains `mb-3`, and its bottom border goes transparent. Same
rule as the diff panel's header, so the two surfaces line up as right-panel
tabs.

**`FileSurfaceAction`** — one toolbar control. With no `pressed` prop it is a
`Button variant="ghost" size="icon-sm"`; with one it is a `Toggle
variant="ghost" size="sm"`. Either way `shrink-0`, with the label as both
`aria-label` and tooltip.

**`FileSurfaceNotice`** — `role="status"`, `shrink-0 border-b border-warning/20
bg-warning-surface px-3 py-1.5 text-2xs text-warning-foreground`.

**`FileSurfaceLoading`** — `role="status"`, `aria-label` **"Loading file"**,
centred in the remaining space, a `lg` spinner in `--muted-foreground`.

**`FileSurfaceFailure`** — `role="alert"`, centred column, `gap-3 px-6
text-center text-xs leading-relaxed`: the message in `--destructive`, then an
optional **"Try again"** button (`rounded-md border border-input px-2.5 py-1
text-xs`, hover `bg-accent`, focus-visible 2px inset `--ring`).

**Scoped select-all** — Cmd/Ctrl+A inside a preview selects only that preview,
not the whole app. Modifier is Cmd on macOS and Ctrl elsewhere, no Shift or
Alt, the event must originate inside the surface, and it is skipped when the
origin (read from the composed path, so inputs inside shadow roots count) is an
`input` or `textarea`.

## Explorer column (`FileExplorerPane`)

An `aside` with `aria-label` **"File explorer"**, `relative flex min-h-0
min-w-0 shrink-0 bg-background`. Resizable it gains `border-l
border-border/60` and an explicit width; not resizable it is `flex-1` and fills
the row.

| Value | Number |
| --- | --- |
| minimum | 160px (callers may raise it) |
| maximum | `max(min, min(560, rowWidth − 256))` |
| default | 256px, or `min(256, rowWidth × fraction)` clamped to the minimum when the caller passes a fraction |
| storage key | `t3code.fileExplorerWidth`; the diff panel passes `t3code:diff-file-tree-width` |

256px is the file content's own reserve: the pane never grows past
`rowWidth − 256`. A responsive default is never shrunk to make that reserve.
Both the cap and the responsive default are measured in the ref callback and on
every resize of the row.

The handle is `RightPanelResizeHandle` on the pane's left edge (see
`panel-right-tabs.md` for its look), `tabIndex 0`, with
`aria-valuenow/valuemin/valuemax`, label **"Resize file explorer"** or the
caller's own (**"Resize Changes files"** from the diff panel). Keys, with no
Alt/Ctrl/Meta: **ArrowLeft** +16px, **ArrowRight** −16px (the pane is on the
right, so left-arrow widens it), **Home** to the minimum, **End** to the
maximum.

## Tree column (`FileBrowserPanel`)

`flex min-h-0 flex-1 flex-col bg-background`, carrying
`data-file-browser-panel="<environmentId>:<cwd>"` and, when it is the panel's
find responder, `data-panel-find-responder`.

### Toolbar

`flex h-10 min-h-10 shrink-0 items-center gap-1 border-b border-border/60
bg-background px-2`; inside an inline preview panel it is **36px** (`h-9
min-h-9`) with `mb-1` and a transparent bottom border. Note this differs from
`FILE_SURFACE_SUBHEADER_CLASS` (28px, `mb-3`) — the tree's toolbar is taller
because it holds a field.

1. **Refresh** — `Button variant="ghost" size="icon-xs"` with the spinning
   `RefreshIcon`, `aria-label` **"Refresh workspace files"**, tooltip
   **"Refresh files"** or **"Refreshing…"**.
2. **Search** — `InputGroup variant="ghost"`, 28px, `flex-1`; input
   `role="searchbox"`, `size="sm"`, placeholder **"Search files"**,
   `aria-label` **Search `<project>` files**, spellcheck off, and the panel's
   `data-workspace-focus-default`. Escape with a value closes the search (and
   is stopped, so the panel does not also close); Escape with no value closes
   it and blurs. IME composition is ignored.
3. **Expand / collapse all** — `icon-xs ghost` with 14px `ChevronsDownUpIcon`
   or `ChevronsUpDownIcon`, `aria-label` and tooltip **"Collapse all
   folders"** / **"Expand all folders"**. Hidden when there are no directories,
   and hidden for a host folder, where a full traversal is too expensive.

**Cmd/Ctrl+F** anywhere in the column focuses the search field (no Alt, no
Shift).

### States, in order

- **Error** (tree or path search): a full-width button, `p-4 text-left text-xs
  leading-relaxed text-destructive`, reading **`<error>` Click to retry.**,
  which refreshes.
- **Truncated search**: `px-3 py-1 text-xs text-muted-foreground` — **"More
  matches available. Refine your search."**
- **Loading**: `role="status"` **"Loading files…"** at `px-3 py-1 text-xs
  text-muted-foreground`; once there are rows to show it is demoted to
  `sr-only`, so the tree does not flicker.
- **No search match**: `role="status"` **"No matching files."** at `px-3 py-4
  text-xs text-muted-foreground`, and only once everything has settled with no
  error.
- **Tree**: the Pierre file tree, `aria-label` **`<project>` files**,
  `min-h-0 flex-1 overflow-hidden`.

### Tree behaviour

Model options: right-click context menu, drag-and-drop in but never droppable,
**compact** density, search mode **hide non-matches**, empty directories
flattened, everything **closed** initially, the T3 icon set.

- Selecting a row that is a file opens it. A click on an already-selected row
  opens it too, because the tree emits no change for its sole selected row —
  the handler reads the selection before the click and checks the composed path
  for that row's `data-item-path`, so a click never double-opens.
- A modified click (Ctrl/Cmd/Shift/Alt), a non-primary button, or a drag in
  progress opens nothing.
- An expanded directory that is still loading gets a row decoration: the
  loading icon with the title **"Loading…"**.
- Rendering a row revalidates its directory — the renderer is the only signal
  of what is on screen.
- Dragging a row out produces a file mention for the composer. The dragstart is
  captured before the tree's own selection so the selection sees the drag flag,
  and the drag end deselects the dragged row.
- Wheel, pointer-down, touch-start and any key stop the panel following a
  reveal.

### Row context menu

Native, built through the local API, captured before the tree's own handler so
the pointer position is known. Items, in order:

1. **Open preview** — only for a file whose markdown can be previewed and when
   the caller handles it.
2. the shared file context-menu items (open-with entries included; their ids
   start `editor:`).
3. **Download** — only when a download handler exists and the row is not a
   directory.
4. **Copy path** — copies the host path (`cwd` joined with the relative path).
5. **Copy mention** — copies the composer mention.
6. **Add to chat** — inserts `<mention> ` at the end of the composer, ensuring
   a leading boundary.

Failures raise error toasts: **"Failed to copy path"** / **"Failed to copy
mention"** with the thrown message or **"An error occurred."**; **"Unable to
add to chat"** with **"Open a chat for this project and try again."** when no
composer is mounted, or **"The chat isn't ready to accept input right now."**
when the insert is refused.

The tree's own outside-click handler would dismiss the native menu before the
click lands, so the tree is closed first, restoring focus only when the pointer
event was not fresh.

## File surface (`FilePreviewPanel`)

`flex min-h-0 flex-1 flex-col overflow-hidden bg-background`.

### Access gate

For a non-attachment with no read access: a centred `gap-2 text-sm
text-muted-foreground` row with a 16px spinner and **"Checking file
access..."** while the probe runs, else `p-4 text-sm text-muted-foreground`
with the access error, else **"This connection cannot read host files."**

### Subheader

Rendered only when there is a breadcrumb path and trail. Uses
`FILE_SURFACE_SUBHEADER_CLASS`, and holds:

1. A horizontal `ScrollArea` (`radius="none"`, scrollbars hidden, scroll fade),
   `min-w-0 flex-1`, marked `data-file-breadcrumbs`, holding the breadcrumbs at
   `text-xs` in a `w-max min-w-full` row. After the path or trail changes, the
   deepest crumb is scrolled into view (`inline: "end"`) and then the current
   crumb is scrolled into view (`inline: "nearest"`) — so the deepest crumb
   shows when it fits but never at the cost of the current one.
2. **Open in** picker (compact), for an absolute path on the primary or host
   environment, or when the remote open mode is not local-exec.
3. **Rendered toggle**, where the file has a rendered mode. Icons: 14px
   `Code2Icon` while rendered, else `Table2Icon` for a table, else `EyeIcon`.
   Labels:

   | Mode | Rendered | Source |
   | --- | --- | --- |
   | mermaid | "Show Mermaid source" | "Show rendered diagram" |
   | markdown | "Show markdown source" | "Show rendered markdown" |
   | table | "Show source" | "Show table" |
   | html | "Show HTML source" | "Show rendered page" |

4. **Word wrap** — 14px `WrapTextIcon`, **"Enable word wrap"** /
   **"Disable word wrap"**, only while raw text is shown.
5. **Copy contents** — 14px `CopyIcon`, or `CheckIcon` with the label
   **"Copied"** after a copy.
6. **Large-file actions** — for a large text file with an absolute path.
7. **Open file in preview browser** — 14px `Globe2`, label **"Open file in
   preview browser"**. On failure, a stacked thread toast **"Unable to open
   file in browser"** with the thrown message or **"An error occurred."**
8. **Save file** — 14px `DownloadIcon`, label **"Save file"**.
9. **Explorer toggle** — 14px `FolderTree`, **"Show file explorer"** /
   **"Hide file explorer"**, only for a non-host file with something previewed.

### Notices

- Read-only connection (a workspace file, not an attachment or host file, with
  no write access and the probe settled): `shrink-0 border-b px-3 py-1.5
  text-2xs text-muted-foreground` — **"Read-only connection. Unsaved edits are
  kept until write access returns."**
- Truncated preview: the warning-surface notice — **Preview limited to the
  first 1 MB of a `<n>` byte file.**

### Body

`flex min-h-0 flex-1 overflow-hidden`: the content column
(`min-w-0 flex-1 overflow-hidden`, `hidden` when nothing is previewed) and then
the explorer pane.

When an editor may open, the column starts with a 1px `sr-only` focus target
(`tabIndex -1`, `data-workspace-focus-default`, `data-file-content-focus`,
`aria-label` **"File contents"**). Panel focus lands there and hands off to the
editor a microtask later, once the editor has attached; the `sr-only` box is
clipped so clicks in the file never reach it.

Preview selection, first match wins:

| Condition | Rendered as |
| --- | --- |
| a folder | nothing |
| an attachment | `AttachmentFilePreview` |
| video | `WorkspaceVideoPreview` |
| audio | `WorkspaceAudioPreview` |
| image | `WorkspaceImagePreview` |
| a browser-rendered file (HTML) | `WorkspaceBrowserPreview` |
| large text | `WorkspaceLargeTextPreview` (with the table delimiter or markdown cwd when those modes are on) |
| a document, or a read that failed as `binary_file` | `WorkspaceDocumentPreview` |
| read error with no data | the error block below |
| no data yet | a centred `lg` spinner in `--muted-foreground` |
| mermaid, rendered | `MermaidFilePreview` in a `Suspense` with `FileSurfaceLoading` |
| markdown, rendered | `RenderedMarkdownSurface`, read-only when truncated, flagged read-only, a host file, or without write access |
| a delimited file, rendered | `DelimitedTablePreview` |
| truncated, read-only, host, or no write access | `SourceFilePreview` |
| otherwise | `EditableFileSurface` inside a `DiffWorkerPoolProvider` |

**Read-error block** — `role="alert"`, scrollable, centred: the message (from
the structured read error, else the plain error) in `--destructive`; then, when
a path was attempted, **"Attempted path"** with the path in a `block break-all
font-mono text-foreground select-all` code element; then, for a workspace file,
**Workspace folder: `<cwd>`. Check the link's path or locate the file in
Files.** with the folder in a `break-all font-mono select-all` code element.

Keys for each preview are chosen so a change of file, thread, theme, render
mode or refresh revision remounts it; a refresh bumps a revision that also
re-mints embedded image URLs, whose cached URLs would otherwise keep the old
bytes.

### Explorer column

`FileExplorerPane` with `resizable` only when a file is previewed — with no
file the tree fills the surface. It wraps `FileBrowserPanel` in a `contents`
div that moves focus to the editor on a tree row click or Enter.

The browser is keyed `<environmentId>:<hostFolderPath or cwd>`; for a host
folder it is passed the host path as both cwd and project name and the
`hostFolder` flag, and its selected path becomes the trail's child of that host
path. It answers the panel's find only when nothing is previewed. Choosing
**Open preview** from its menu turns the markdown preference on and then opens
the file. Its refresh callback refreshes the previewed file too — except for a
document, PDF or media file, which only get a revision bump.

### Preferences

| Key | Meaning |
| --- | --- |
| `t3code.fileExplorerOpen` | explorer open |
| `t3code.fileExplorerWidth` | explorer width |
| `t3code.renderMarkdown` | prefer rendered markdown |
| `t3code.renderBrowserFile` | prefer rendered HTML |
| `t3code.renderTable` | prefer the table view |
| `t3code.diffFileTreeOpen` | the diff panel's own tree (see `panel-diff.md`) |

Word wrap has a session override on top of the client `wordWrap` setting.

## Breadcrumbs (`FileBreadcrumbs`)

A `nav` with `aria-label` **"File path"**, `flex h-full`, holding an `ol` of
crumbs. Each `li` is `flex min-w-0 shrink-0 items-center` and carries
`data-file-crumb` and `data-current-file-crumb`.

- The current crumb is a `span` with `aria-current="page"` around a label.
- A host-path crumb that is not a listable folder is a plain label.
- Every other crumb is a folder button that navigates there.
- Between crumbs: for a host path, a 14px `ChevronRightIcon` at
  `mx-1 text-muted-foreground/60`; otherwise a **folder-contents menu**
  trigger — `mx-0.5 h-5 w-4 rounded-sm text-muted-foreground/60` with a 14px
  chevron, `aria-label` **Browse `<folder>`**, hover and open
  `bg-accent text-foreground`, focus-visible 2px inset `--ring`, and a
  `-inset-3` touch target on a coarse pointer.

Folder-contents menu, aligned `start` / `bottom`:

- When the folder has a listable parent: a **Back to `<parent>`** item with an
  `ArrowLeftIcon` that does **not** close the menu, then a separator.
  **ArrowLeft** in the menu does the same.
- Then one of:
  - a disabled item with a spinner, **"Loading folder…"**;
  - a clickable **"Retry loading folder"** item with the refresh icon (does not
    close);
  - disabled **"This folder is no longer available."**;
  - disabled **"No entries from this folder are available in the partial
    workspace index."** when the index was truncated, else **"This folder is
    empty."**;
  - a radio group of entries, each with its file-type icon and its name, the
    current file checked; choosing one closes the menu and opens the file.
- A trailing separator plus **"Refresh failed. Retry"** when the refresh failed
  but stale entries are still shown.
- A trailing separator plus disabled **"Some workspace entries are not
  shown."** when the index was truncated.

Reopening the menu, or a change of crumb or file, resets it to the crumb's own
folder and closes it.

## Data

| Source | Used for |
| --- | --- |
| the project files query (per environment and cwd) | the tree's entries, lazily per directory, keyed by the workspace mutation id |
| the path search query | search results, with truncation reported |
| the directory entries query | each breadcrumb folder menu |
| the file read | contents, byte length, truncation, read-only flag, structured read errors (including `binary_file`) |
| the filesystem read/write access probe | the gates above |
| `server.configValue` | the available editors for the open-in picker |

## Gaps

The individual previews are not laid out. A porting worker will need, for each
of the components listed at the top of this spec, its own pass over: the
toolbar it adds inside the content column, its own empty, loading, error and
password-prompt states, and its zoom and page controls. The chrome around them
— subheader, notices, loading, failure, select-all — is fully specified here,
as is which preview is chosen for which file.

## Screenshot-review checklist

1. As a right-panel tab, the file subheader is 28px with a transparent bottom
   border and 12px of space beneath; the tree's own toolbar is 36px with `mb-1`.
2. Standalone, both are 40px with a `--border/60` bottom border.
3. The explorer sits on the **right** of the content column with a left border
   and its own handle; with no file open it fills the surface and has no handle.
4. Explorer width clamps: never below 160px, never above 560px, and never past
   `rowWidth − 256`.
5. Keyboard resize works on the handle: ArrowLeft widens, Home and End jump to
   the bounds.
6. Tree rows are the compact density, closed on first paint, with empty
   directories flattened into one row.
7. An expanding directory shows the loading decoration with the "Loading…"
   title.
8. Search with no match shows "No matching files." only after loading settles,
   never flickering between the two.
9. A truncated search shows "More matches available. Refine your search." above
   the tree.
10. The error row is full-width, `--destructive`, and clickable, ending in
    "Click to retry."
11. Breadcrumbs scroll horizontally with a fade and keep the current crumb in
    view; the chevrons between crumbs are buttons, not decorations.
12. A folder menu shows the entry icons and checks the current file.
13. The read-only notice is a plain bordered strip; the truncation notice is on
    `--warning-surface` with a `--warning/20` border.
14. The read-error block shows the attempted path and the workspace folder, both
    selectable in one click.
15. Cmd/Ctrl+A inside a preview highlights only the preview.
