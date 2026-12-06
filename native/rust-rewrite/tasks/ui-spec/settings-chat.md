# settings-chat

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.chat.tsx` → `ChatSettingsPanel`
- `apps/web/src/components/settings/SettingsPanels.tsx` lines 1243–1626
  (`ChatSettingsPanel`, `ToolCallVisibilityRow`, `ScreenReaderAnnouncementsRow`,
  `ScreenReaderWindowTitleRow`) and the label tables at 144–175
- `apps/web/src/components/settings/AdvancedSettings.tsx` (45)
- `apps/web/src/components/settings/settingsSearch.ts` (titles, anchors)

Route path: `/settings/chat`. **Device-only** — no scope sentence, no gate.

The modifier shown in labels and descriptions is `⌘` on macOS
(`isMacPlatform(navigator.platform)`) and `Ctrl` elsewhere. It appears in three
option labels and four descriptions; a port must substitute the platform key the
same way.

## Component tree

```
SettingsPageContainer
├ SettingsSection id="composer"     "Composer"
│   ├ SettingsRow "Rich text composer"   #composer-rich-text
│   ├ SettingsRow "Send shortcut"        #send-shortcut
│   └ AdvancedSettings (collapsed fold, label "Advanced")
│       └ SettingsRow "Show skills in slash menu"  #skills-in-slash-menu
├ SettingsSection id="follow-ups"   "Follow-ups"
│   └ SettingsRow "Follow-up behavior"   #follow-up-behavior
├ SettingsSection id="side-threads" "Subagents and side chats"
│   └ SettingsRow "Open subagents and side chats in"  #side-thread-open-target
├ SettingsSection id="activity"     "Activity"
│   └ SettingsRow "Tool calls in chat"   #tool-call-visibility
└ SettingsSection id="screen-reader" "Screen reader"
    ├ SettingsRow "Screen reader announcements"  #screen-reader-announcements
    └ SettingsRow "Screen reader window title"   #screen-reader-window-title
```

### The Advanced fold

Last child of the Composer card. Trigger: full width, min-height 40, padding
inline 12 (`sm:` 16), `text-xs font-medium`, `--muted-foreground` turning
`--foreground` on hover, bottom corners rounded 12 while closed and square while
open, focus ring 2px inset. A 14px `ChevronRight` rotates 90° in 150ms on open
(no transition under reduced motion). Label: **"Advanced"**. The panel adds a 1px
`--border/50` top border and divides its rows the same way. Closed by default;
it opens itself when a settings search jumps to a row inside it.

## Rows

**Rich text composer** — Switch, `aria-label` "Rich text composer".
Description: "Show formatted Markdown as you type."

**Send shortcut** — Select `size="sm"`, width `w-auto min-w-0 max-w-full` (hugs
its label), `aria-label` "Send shortcut". Options:

1. "Enter" (`enter`)
2. "⌘ + Enter for multiline prompts" (`mod-enter-multiline`)
3. "⌘ + Enter always" (`mod-enter`)

Each item is a row with the label on the left and, for the current value, a
`Check` icon on the right (gap 16). Description: "Choose when Enter sends a
prompt or inserts a new line".

**Show skills in slash menu** — inside the Advanced fold. Switch, `aria-label`
"Show skills in slash menu". Description: "Also include skills in the / command
menu. Skills always appear when you type $."

**Follow-up behavior** — Select `size="sm"`, `w-auto min-w-0`, `aria-label`
"Follow-up behavior". Options "Queue" and "Steer". The description depends on the
send shortcut:

- `mod-enter-multiline`: "Queue follow-ups while the agent runs or steer the
  current run. Press ⌘ + Enter for single-line prompts or ⌘ + Shift + Enter for
  multiline prompts to do the opposite for one message."
- `mod-enter`: "Queue follow-ups while the agent runs or steer the current run.
  Press ⌘ + Shift + Enter to do the opposite for one message."
- `enter`: "Queue follow-ups while the agent runs or steer the current run.
  Press ⌘ + Enter to do the opposite for one message."

**Open subagents and side chats in** — Select `size="sm"`, `w-auto min-w-0`,
`aria-label` "Open subagents and side chats in". Options "Side panel" (`panel`)
and "Main view" (`main`). Description, with the alternative naming the *other*
target:

- value `panel`: "Where a click opens a subagent, a side chat, or a thread on a
  linked environment. ⌘-click or middle-click opens it in the main view instead."
- value `main`: "…opens it in the side panel instead."

**Tool calls in chat** — Select `size="sm"`, width 100% / 160px (`sm:w-40`),
`aria-label` "Tool calls in chat". Options: "Show all", "Hide successful",
"Hide all", "Zen". Description: "Hide the commands, edits, and searches agents
run. Hide successful keeps failures. Zen shows only final answers. Approvals,
questions, and errors always show."

**Screen reader announcements** — Select `size="sm"`, width 100% / 192px
(`sm:w-48`), `aria-label` "Screen reader announcements". Options: "Status only",
"Status and messages", "Everything". Description: "What a screen reader hears
from the open thread: a turn starting, needing you, and ending. Status and
messages adds what the agent writes before its last message. Everything adds
each step."

**Screen reader window title** — Switch, `aria-label` "Screen reader window
title". Description: "Start the window title with the thread's status, like Needs
approval, and its name, so screen readers read them first when you switch apps.
Taskbars, shared screens, and time trackers see it too."

## States

- No loading, empty or error state; the page reads the device settings store.
- Each row shows a reset arrow once its value differs from
  `DEFAULT_UNIFIED_SETTINGS` ("Reset to default" tooltip).
- Nothing on this page is server-scoped, so no managed/permission overlay.
- The Advanced fold has two states, closed (default) and open; opening it
  changes the card's bottom corners from 12px radius to square.

## Interactions and keyboard

- Switches and selects write on change, immediately.
- Advanced trigger: click, `Enter` or `Space` toggles; the chevron animates.
- A search jump to `#skills-in-slash-menu` opens the fold first, then scrolls,
  focuses and pulses the row.
- The page describes, but does not own, the composer shortcuts
  (Enter / ⌘+Enter / ⌘+Shift+Enter); those live in COMPOSE.

## Data

No RPC tags. Keys written through `useUpdateScopedSettings`:

| Row | Key | Values |
| --- | --- | --- |
| Rich text composer | `composerRichTextEnabled` | bool |
| Send shortcut | `sendShortcut` | `enter` \| `mod-enter-multiline` \| `mod-enter` |
| Show skills in slash menu | `showSkillsInSlashMenu` | bool |
| Follow-up behavior | `followUpBehavior` | `queue` \| `steer` |
| Open subagents and side chats in | `sideThreadOpenTarget` | `panel` \| `main` |
| Tool calls in chat | `toolCallVisibility` | `showAll` \| `hideSuccessful` \| `hideAll` \| `zen` |
| Screen reader announcements | `screenReaderAnnouncements` | `status` \| `messages` \| `everything` |
| Screen reader window title | `screenReaderWindowTitle` | bool |

`sendShortcut` is read back by the Follow-ups description, so changing it
rewrites that text without a reload.

## Checklist

1. Five sections in order: Composer, Follow-ups, Subagents and side chats,
   Activity, Screen reader.
2. Eight rows; exactly one of them ("Show skills in slash menu") is hidden
   behind the Advanced fold.
3. Advanced trigger is 40px tall, 12px text, chevron 14px, rotates on open.
4. Send-shortcut options show the platform modifier (⌘ on macOS, Ctrl
   elsewhere) and a check mark beside the current one.
5. Send shortcut and the two picker rows in Follow-ups / Subagents hug their
   content; Tool calls is 160px and Screen reader announcements 192px on
   desktop, both full width below 640px.
6. Follow-up description changes with the send shortcut (three variants).
7. Side-thread description names the *opposite* target.
8. Three switch rows: rich text, skills in slash menu, screen reader window
   title.
9. Long descriptions wrap at 672px and stay 12px `--muted-foreground`.
10. Reset arrows appear only on changed values.
11. No scope sentence on this page.
