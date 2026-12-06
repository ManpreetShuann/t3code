# settings-keybindings

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.keybindings.tsx` (7) →
  `KeybindingsSettingsPanel`
- `apps/web/src/components/settings/KeybindingsSettings.tsx` (1778)
- `apps/web/src/components/settings/keybindingsSettings.logic.ts`
  (`commandLabel`, group definitions, conflict detection)
- `apps/web/src/components/settings/settingsSearch.ts` (1 row: `keybindings` →
  "Keybindings")

Route path: `/settings/keybindings`. Nav label "Keybindings".

## Layout

```
SettingsPageContainer
├ SettingsSection {...searchableSetting("keybindings")}      the toolbar
│   headerAction = BrowserKeybindingNotice   (web builds only)
│   └ toolbar row: search · [Add keybinding] · [open keybindings.json]
├ 12px muted line when the connection cannot write
└ div[inert while read-only]  flex column, 32px gaps
    ├ SettingsGroup → NewKeybindingSettingsRow        (while adding)
    ├ KeybindingsGroupsSkeleton                       (before load)
    ├ one SettingsSection per command group           (populated)
    └ SettingsGroup → "No keybindings match your search."   (no match)
```

**Toolbar** — a wrapping 8px-gap row, 12px horizontal padding (16px from 640px
up) and 12px vertical:
- the search input: `sm`, placeholder and `aria-label` both **"Search
  keybindings"**;
- an `outline` button with a 16px plus icon, **"Add keybinding"**, disabled while
  a draft row is open or the connection cannot write;
- an `outline` `icon` button with a 16px `FileJsonIcon`, `aria-label` and
  tooltip **"Open keybindings.json"**, disabled without a config path or the
  capability. Failure toast: **"Unable to open keybindings file"** with "The
  keybindings file was not opened."

**Browser notice** (web builds only) — an `icon-micro ghost-muted` button whose
`aria-label` and tooltip are "The browser may claim some shortcuts first. The
desktop app receives them all."

**Read-only** — a 12px `--muted-foreground` line: "Connect an environment to
change keybindings." with nothing connected, else "This connection can view
keybindings but cannot change them." The whole list below is then `inert`.

**Groups** — one `SettingsSection` per command group, id
`keybindings-<groupId>`, title the group's own label.

## A keybinding row

`SettingsRow` per command. Its description, when nothing is bound, reads "No
keyboard shortcut assigned. Click Unassigned to set one."

- **Title** — the command's label, with the raw command id behind a tooltip. An
  overridden binding carries an `outline sm` `Badge`.
- **Shortcut field** — a recorder input, `sm`, `aria-label` `Keybinding for
  <command>`, placeholder **"Press shortcut"** while recording and
  **"Unassigned"** otherwise. An edit button carries `aria-label` `Edit shortcut
  for <command>: <current>`.
- **When clause** — a 24px-tall inline block: a 12px `--muted-foreground/70`
  prefix, then the expression in monospace, truncated, reading **"Always"** when
  empty. Its edit button's `aria-label` is `Edit when clause for <command>`.
- **Row actions** — a 28px `icon-sm ghost-muted` ⋯ button, `aria-label` `Actions
  for <command>`, revealed on hover or focus within the row (and always on a
  coarse pointer): **"Reset to default"**, then two destructive items,
  **"Unassign"** and **"Remove"**.
- **Save** — an `sm` button labelled **"Save"** (translator context "verb"), or
  **"Saving"** while in flight.

### Conflicts and unknown conditions

Under the row, when the binding clashes: `Conflicts with <command>.`, or
`Conflicts with <a, b, c>.`, or `Conflicts with <a, b, c>, and more.` — always
followed by "The most recent matching binding wins when both conditions can
apply." An unrecognised condition reads `Unknown condition: <id>` or `Unknown
conditions: <a, b>`.

### The when-clause editor

Opening it shows a header row: the clause's name in 14px medium on the left and
two `outline compact` buttons on the right, then the expression field —
placeholder **"Always"**, `aria-label` **"When expression"**, `compact`. A parse
error shows as a 11px `--destructive` row with an icon. Below it, the visual
builder:

- a dashed-border, `--muted/15` panel with 12px padding holding two `compact`
  buttons to add a root condition or a root group;
- each condition row: a 8px-gap bordered box (1px `--border/70`,
  `--background/60`, 8px padding) with a `compact` condition `Select`
  (placeholder **"Condition"**), a `compact outline` negate button
  (`aria-label` `Negate <condition>`), and a `ghost icon-sm` remove button;
- each group: the same with `aria-label` **"Negate group"** and a 96px
  (`w-24`) operator select;
- the add row: `outline compact` buttons for a condition and a group.
- When the expression cannot be parsed the builder is replaced by "Fix the
  expression above to continue editing visually."

## The new-keybinding row

A `SettingsRow` titled **"New keybinding"**, inside its own `SettingsGroup`
above the groups.

- **Command** — a `sm` `SelectButton` opening a 384px (`w-96`) combobox,
  `aria-label` **"Command"**, with a search field (placeholder and `aria-label`
  **"Search"**, translator context "search field placeholder") and the empty
  state **"No results found."** Until a command is chosen the trigger reads
  "Command".
- **Shortcut** — the same recorder, `aria-label` `Keybinding for new
  keybinding` or `Keybinding for <command>`, placeholders "Press shortcut" /
  "Unassigned".
- **When clause** — the same inline block; its edit button's `aria-label` is
  `Edit when clause for new keybinding` or `Edit when clause for <command>`.
- **Buttons** — an `sm` **"Save"**/"Saving" button, disabled until the draft is
  valid, and a cancel control: an `icon-sm ghost-muted` button with `aria-label`
  **"Cancel new keybinding"**, plus a **"Cancel"** label.

## States

loading (skeleton groups) · populated · filtered to nothing ("No keybindings
match your search.") · adding a keybinding · recording a shortcut · a conflict ·
an unknown condition · an unparsable when clause · saving a row · read-only
(two sentences, inert list) · web build (the browser notice). Failure toasts:
"Unable to open keybindings file", **"Unable to save keybinding"** ("The
keybinding was not saved."), **"Unable to remove keybinding"** ("The keybinding
was not removed.").

## Data

- The keybinding list, the command catalogue (`commandOptions`), the available
  when-variables and the config path all come from the connected environment's
  keybindings state; `canWriteSettings` and `canOpenKeybindingsFile` are
  capability/scope checks.
- Writes: save (with a flag for "this is a new binding"), reset, unassign and
  remove, each by command plus when-clause. The file itself is
  `keybindings.json`, opened through the desktop/server open-file call.
- Anchor ids: the section ids `keybindings-<group>` plus the registry row
  `keybindings`.

## Gaps

The when-clause expression grammar, the shortcut recorder's key normalisation
and the conflict algorithm live in `keybindingsSettings.logic.ts` and the
recorder hook. This spec fixes the UI, the strings and the row anatomy; a worker
porting the editor needs those two files as well.

## Checklist

1. A toolbar section at the top: search field, "Add keybinding", and a JSON-file
   icon button.
2. In the web build the section header carries a small info button with the
   browser-shortcuts sentence.
3. Without write access, a 12px line above the list and the whole list inert.
4. One section per command group, titled with the group's label.
5. Each row shows the command, a shortcut field reading "Unassigned" when empty,
   and a when clause reading "Always" when empty.
6. Row actions hide until hover or focus, and stay visible on touch.
7. The actions menu lists Reset to default, then Unassign and Remove in
   destructive styling.
8. Conflicts print the comma list plus the "most recent matching binding wins"
   sentence.
9. The new-keybinding row sits above the groups with a 384px command combobox.
10. An empty search shows the centred "No keybindings match your search." with
    48px vertical padding.
11. Save buttons read "Save" and switch to "Saving" in place.
