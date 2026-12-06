# `panel-native-menu` — the desktop application menu, native context menus and the titlebar

Family: NATIVE. Read `_TOKENS.md` first.

## Originals read

- `apps/desktop/src/window/DesktopApplicationMenu.ts` (447 lines)
- `apps/desktop/src/electron/ElectronMenu.ts` (320 lines)
- `apps/desktop/src/window/DesktopWindow.ts` (titlebar options, zoom, menu
  action dispatch)
- `apps/web/src/components/WorkspacePageHeader.tsx`
- `apps/web/src/index.css:131-175` (`--workspace-topbar-height`, the `.wco`
  block), `index.css:1866-1895` (`.drag-region`)

Not a route and not drawn by the web app: this is the OS menu bar, the OS
context menu, and the window frame the web app paints into. The whole file is
platform-conditional, so a GPUI port needs all three branches.

## The application menu

Built once from a template and installed with `Menu.setApplicationMenu`. It is
**rebuilt on every locale change**, and the saved language is applied **before
the first build**, so the menu never starts in English and then switch. Port that
order; a menu built before settings load is a visible bug on a non-English
install.

Every click runs through one wrapper that annotates the action, opens a span and
logs a `DesktopApplicationMenuActionError` on failure. A failing menu item never
throws into Electron.

### macOS only: the app menu

Titled with the app's display name.

| Item | Accelerator | Action |
| --- | --- | --- |
| **"About {appName}"** | | `about` role |
| **"Check for Updates..."** | | the update check, below |
| separator | | |
| **"Settings..."** | `CmdOrCtrl+,` | dispatches `open-settings` to the renderer |
| separator | | |
| **"Services"** (context: *macOS app menu item*) | | `services` role |
| separator | | |
| **"Hide {appName}"** | | `hide` role |
| **"Hide Others"** | | `hideOthers` role |
| **"Show All"** (context: *macOS app menu item, shows hidden apps*) | | `unhide` role |
| separator | | |
| **"Quit {appName}"** | | `quit` role |

"Check for Updates..." and "Settings..." use three ASCII dots.

### File

| Item | Accelerator | Platform | Notes |
| --- | --- | --- | --- |
| **"Settings..."** | `CmdOrCtrl+,` | not macOS | followed by a separator |
| **"Close Developer Tools"** | `CmdOrCtrl+W` | all | **hidden** (`visible: false`) |
| **"Close Window"** | | macOS | closes the focused window |
| **"Exit"** (context: *File menu item, quits the app*) | | Windows | `quit` role |
| **"Quit"** | | Linux | `quit` role |

The hidden `Cmd/Ctrl+W` item is the point of this menu. The comment states the
rule: *"Cmd/Ctrl+W belongs to the renderer's tab close; it must never close the
window."* The hidden item claims the chord for closing DevTools when DevTools is
focused — it walks every live `webContents` for the one with DevTools focused —
and otherwise the renderer keeps it. A port that binds `Cmd+W` to window close
breaks tab closing.

### Edit

`undo`, `redo`, separator, `cut`, `copy`, `paste`, then **"Paste as Text"**
(`CmdOrCtrl+Shift+V`), then `delete`, separator, `selectAll`. Every role carries
its own label with the i18n context *Edit menu item*.

On macOS a separator and a **"Speech"** submenu (context: *menu, text-to-speech*)
follow, holding **"Start Speaking"** and **"Stop Speaking"**.

"Paste as Text" has two paths, and the split matters:

- triggered **by the accelerator**: Chromium pastes this chord itself on every
  platform but macOS, so only macOS acts, and it calls `pasteAndMatchStyle`
  **synchronously**. The comment gives the reason: a renderer round trip can
  land after the terminal's own clipboard read.
- triggered **by clicking the menu item**: dispatches `paste-as-text` to the
  renderer.

`paste-as-text` is also the one dispatched action that does **not** reveal the
window first; every other menu action does.

`pasteAndMatchStyle` targets the focused `webContents`, preferring its
`hostWebContents`, because a mounted guest can report focus while the host owns
the focused frame.

### View

| Item | Accelerator (macOS / other) | Visible | Action |
| --- | --- | --- | --- |
| **"Reload"** | `CmdOrCtrl+R` | yes | `reload` on the main contents |
| **"Force Reload"** | `Shift+CmdOrCtrl+R` | yes | `forceReload` |
| **"Toggle Developer Tools"** | `Alt+Command+I` / `Ctrl+Shift+I` | yes | `toggleDevTools` |
| separator | | | |
| **"Actual Size"** | `CmdOrCtrl+0` | yes | zoom `reset` |
| **"Zoom In"** | `CmdOrCtrl+=` | yes | zoom `in` |
| **"Zoom In"** | `CmdOrCtrl+Plus` | no | zoom `in` |
| **"Zoom In"** | `CmdOrCtrl+Shift+=` | no, macOS only | zoom `in` |
| **"Zoom Out"** | `CmdOrCtrl+-` | yes | zoom `out` |
| **"Actual Size"** | `CmdOrCtrl+num0` | no | zoom `reset` |
| **"Zoom In"** | `CmdOrCtrl+numadd` | no | zoom `in` |
| **"Zoom Out"** | `CmdOrCtrl+numsub` | no | zoom `out` |
| separator | | | |
| **"Toggle Full Screen"** | | yes | `togglefullscreen` role |

Two comments explain the duplicates. Native reload, DevTools and zoom roles
target the **focused guest**, so these are custom items that target the app's own
contents instead. And the keypad entries exist because *"Keypad codes do not
match number-row accelerators"* — so the keypad `+`, `-` and `0` each need their
own hidden item.

A port must keep both the visible item and its hidden aliases, or a numpad or a
shifted `+` silently stops zooming.

### Window

`role: "windowMenu"` with an **explicit submenu**, because Electron's default
Window submenu adds a `Ctrl+W` close role off macOS — the chord the renderer
owns.

`minimize` (context: *Window menu item*), `zoom` (context: *Window menu item,
resizes the window*), and on macOS a separator plus **"Bring All to Front"**.

### Help

`role: "help"` with a single **"Check for Updates..."**, the same click as the
macOS app menu's.

## Native context menus

The renderer sends a flat item list; `ElectronMenu` normalizes it and pops a
native menu, resolving to the chosen item's id (or none).

Normalization rules, in order:

1. an item without a string `id` **and** a string `label` is dropped
2. an item with `header: true` is dropped — *"Native menus cannot display the
   web fallback's decorative headers"*
3. `detail` is folded into the label as `"{label} ({detail})"`
4. `destructive`, `disabled`, `separatorBefore`, `checked` and `iconImage` carry
   through
5. a submenu whose children all normalize away drops its parent too

Template building:

- a single `&` in a label is doubled, because Electron reads it as a mnemonic
  marker and drops it
- `separatorBefore` appends a separator, never two in a row and never leading
- the **first** destructive item inserts a separator before it, unless the
  section already started with an explicit separator or the menu is empty
- `checked` makes the item a `checkbox`
- an item with children gets a submenu; a leaf gets a click that resolves the id
- `iconImage` is a renderer-supplied 32px PNG data URL, added as a **2x**
  representation so it stays 16pt and sharp on Retina
- a destructive **leaf** on macOS gets the system `trash` named image, resized to
  12x12 and marked as a template image, cached after the first build. Off macOS
  there is no destructive icon.
- popup coordinates are renderer CSS points multiplied by the window's zoom
  factor and floored; a non-finite or negative point is dropped so the menu pops
  at the cursor instead

## The titlebar and window controls

The window is frameless on every platform, and the web app paints the strip.

| Platform | Title bar | Controls |
| --- | --- | --- |
| macOS | `titleBarStyle: "hiddenInset"` | traffic lights at x 16, y `52/2 - 7` = **19** |
| others | `titleBarStyle: "hidden"` with a `titleBarOverlay` | overlay height **40**, colour `#01000000`, symbol `#1f2937` light / `#f8fafc` dark |

The overlay colour is `#01000000`, not `#00000000`, with the comment
*"#00000000 does not work correctly on Linux"* — one unit of alpha to stay
transparent in practice. The symbol colour is re-applied on every theme change
through `setTitleBarOverlay`.

`--workspace-topbar-height` is **52px** by default. Under Window Controls Overlay
(the `.wco` class) it becomes `max(40px, env(titlebar-area-height, 52px))`, and
`--workspace-native-controls-inset` becomes the width the OS controls take on the
right, plus 12px.

`WorkspacePageHeader` is the strip every full-page screen puts at the top:

```
header  height exactly var(--workspace-topbar-height), locked by
        h-[…]! min-h-[…]! max-h-[…]!
        shrink-0, items-center, gap 12
        pl var(--workspace-gutter-start), pr var(--workspace-gutter-end)
        + `drag-region` when electron
        + `wco:pr-(--workspace-native-controls-inset)` when reserving controls
        + the collapsed-sidebar titlebar inset class
        padding transitions only while panel animations are on and motion is allowed
```

`.drag-region` is `-webkit-app-region: drag`, with three corrections a port must
keep in some form:

- children are reset to `-webkit-app-region: initial`, not `none`: Electron 44
  inherits the region, and an explicit `none` is treated as `no-drag` and breaks
  titlebar dragging, while `initial` emits no rectangle at all
- buttons, inputs, textareas, selects and anchors inside are `no-drag`
- an element marked `data-drag-region-clipped-no-drag` resets its descendants,
  so Electron does not collect unclipped `no-drag` rects for scrolled tabs over
  an adjacent drag region

So: the strip is draggable, every control inside it is not, and the right-hand
padding grows to clear the OS buttons only where the OS draws them inside the
page.

`welcome.md` and `NoProjectsHero` both include this header on Electron with the
comment *"The desktop window only moves where CSS opts in, so keep a titlebar
strip"* — a full-page screen without it is a window the user cannot drag.

## Data

- IPC to the renderer: `dispatchMenuAction(action, {reveal})` for
  `open-settings` and `paste-as-text`
- window commands: `zoomMain("in" | "out" | "reset")`,
  `runMainContentsCommand("reload" | "forceReload" | "toggleDevTools")`,
  `activate`
- `DesktopClientSettings.get` → `language`, read before the first menu build
- `onLocaleChange` → rebuilds the menu, registered once
- context menus resolve to the selected item's id, or none on dismiss
- errors: `DesktopApplicationMenuActionError` (`action`, `cause`),
  `ElectronMenuOperationError` (`operation`, `platform`, `windowId`,
  `itemCount`, `cause`)

## Checklist

1. On macOS the first menu is the app's display name and holds About, Check for
   Updates..., Settings..., Services, the three hide items and Quit, in that
   order with the separators shown above.
2. Off macOS the File menu starts with Settings... and a separator, and ends with
   Exit on Windows and Quit on Linux.
3. `Cmd/Ctrl+W` closes a focused DevTools window and otherwise reaches the
   renderer; it never closes the app window.
4. `Cmd+Shift+V` in a terminal pastes as text on macOS without a round trip, and
   off macOS Chromium handles the chord while the menu item still works.
5. Numpad `+`, `-` and `0` zoom, as do `Cmd+=`, `Cmd+Shift+=` (macOS) and
   `Cmd+Plus`.
6. Reload and Toggle Developer Tools act on the app's own contents, not on a
   focused preview guest.
7. The Window menu off macOS has no Close item.
8. Starting the app with a non-English saved language builds the menu in that
   language, with no English flash, and changing the language rebuilds it.
9. A context menu drops decorative headers and folds an item's detail into
   `label (detail)`.
10. A label containing `&` shows the `&`.
11. The first destructive context-menu item gets a separator above it, and on
    macOS a 12x12 template trash icon; neither appears on other platforms.
12. A context menu pops at the pointer under page zoom, not at a scaled-off
    position.
13. The titlebar strip is exactly `--workspace-topbar-height` tall, draggable,
    and every button in it is not.
14. Under Window Controls Overlay the strip's right padding clears the OS
    buttons, and on macOS the traffic lights sit at 16, 19.
