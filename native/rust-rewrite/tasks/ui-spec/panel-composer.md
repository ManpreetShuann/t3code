# panel-composer — the message composer

Read `_TOKENS.md` first, and `panel-chat-view.md` for the `ComposerSurface` glass and
the lane the composer sits in. The model picker has its own doc,
`panel-model-picker.md`.

## Files read

- `apps/web/src/components/chat/ChatComposer.tsx` (4453)
- `apps/web/src/components/chat/ComposerSurface.tsx` (85) — covered in `panel-chat-view.md`
- `apps/web/src/components/chat/ComposerPrimaryActions.tsx` (545)
- `apps/web/src/components/chat/ComposerControlsBar.tsx` (315)
- `apps/web/src/components/chat/ComposerBanner.tsx` (327)
- `apps/web/src/composerPlaceholder.ts` — `DEFAULT_COMPOSER_PLACEHOLDER`
- `packages/shared/src/keybindings.ts:74-130` — the `composer.*` commands
- `apps/web/src/components/chat/usePromptSuggestion.ts`

## Route path

None. `ChatView` mounts it inside `ComposerSurface.Host`.

## Component tree, top to bottom

```
form  data-chat-composer-form="true"
  mx-auto w-full min-w-0 max-w-(--chat-content-max-width)
  onSubmit=submitComposer
  onKeyDown: Escape cancels a held send
  focus/blur capture drive isComposerFocused and the control collapse check
  drag capture (mention drop) skips the resting-control scope
├ ComposerBanner.Dock
│ ├ ComposerBanner.Column
│ │ ├ ComposerBannerStack items={shelfItems}
│ │ └ [showComposerTopDrawer] ComposerBanner.Attachment
│ │     └ ComposerBanner.Root variant="info" data-chat-composer-top-drawer="true"
│ │       └ [pendingUserInputs.length > 0] ComposerPendingUserInputPanel
│ └ ComposerStashBadge  count, menuOpen, pulseKey
├ [showComposerAttachAction] ComposerAttachInput        (hidden file input)
└ div relative
  └ ComposerSurface.Main  data-inline-resting-controls="true"
    └ div data-chat-composer-surface="true"
         data-chat-composer-mobile-collapsed="true"|"false"
         rounded-2xl (16px) transition-[background-color] duration-200
         drop-over:  bg-accent/45 ring-1 ring-inset ring-primary/70
         projectSelectionRequired: opacity-75
      ├ [collapsed mobile] div flex items-center justify-between gap-2 px-3 py-2
      │   ├ button data-chat-composer-transition-prompt="true"
      │   │    min-w-0 flex-1 truncate bg-transparent p-0 text-left text-sm
      │   │    text-foreground when the prompt has content, else text-placeholder
      │   │    aria-label "Expand composer"
      │   ├ collapsedComposerImagePreviews
      │   └ CollapsedComposerStopAction
      │       └ button size-8 (32px) rounded-full bg-message-action
      │            text-message-action-foreground hover:bg-message-action-hover
      │            disabled:opacity-64 ; Spinner / PlayIcon / a 16px up-arrow path
      ├ div data-chat-composer-body="true"  relative px-4 (16px) pb-2 (8px)
      │      pt-3.5 (14px) sm:pt-4 (16px) ; `hidden` while collapsed on mobile
      │ ├ [stash menu open] ComposerCommandMenuLayer canOverflowTop > ComposerStashMenu
      │ ├ div role="status" aria-atomic class="sr-only"   (the search announcement)
      │ ├ DeferredComposerCommandMenuLayer > ComposerCommandMenu
      │ ├ [queued edit attachments] ComposerQueuedAttachmentRow
      │ ├ composerAttachmentMediaRow
      │ ├ composerAttachmentFileList
      │ └ div relative transition-opacity duration-150 (opacity-65 while a send is held)
      │   ├ [previewFile] ComposerFilePreviewDialog
      │   ├ ComposerPromptEditor
      │   └ [mobile pending answer] div absolute bottom-0 right-0
      │        flex items-center justify-end gap-1 > ComposerPrimaryActions compact
      ├ ComposerPromptLengthValidation  message = provider error ?? submission error
      ├ [speech preview] div aria-label="Live transcription"
      │    mx-3 sm:mx-4 mb-3 flex max-h-32 (128px) flex-col-reverse overflow-y-auto
      │    rounded-lg (8px) border border-border/60 bg-muted/30 px-3 py-2
      │    text-sm leading-relaxed break-words whitespace-pre-wrap
      │    (column-reverse pins the scroll to the bottom; one inner div keeps the
      │     text in normal order: committed in body colour, tentative in
      │     text-muted-foreground)
      ├ div data-chat-composer-footer="true"
      │    flex min-w-0 flex-nowrap items-center overflow-visible px-2 (8px) pb-2 (8px)
      │    + pt-2 when a pending user input is shown
      │    + hidden sm:flex when mobile pending-answer actions own the row
      │ ├ [attach] div me-2 > composerAttachButton
      │ └ div data-chat-composer-actions="right"
      │      data-chat-composer-primary-actions-compact="true"|"false"
      │      flex min-w-0 flex-1 flex-nowrap items-center justify-end gap-2
      │   ├ div data-chat-composer-controls="footer"
      │   │    relative flex min-w-0 flex-1 items-center justify-end gap-0.5 (2px)
      │   │  └ composerControls  → ComposerControlsBar
      │   └ ComposerFooterPrimaryActions
      │        children: ComposerSpeechRecordingPill + ComposerSpeechButton
      │                  + VoiceInputSetup
      └ [inline resting controls] div h-8 (32px)
           └ div absolute bottom-2 inset-x-4 min-w-0
             └ div data-chat-composer-resting-controls="true"
                  relative flex w-max min-w-0 max-w-full items-center gap-1
                  text-muted-foreground/70 [&_button]:text-xs!
                  `invisible` + aria-hidden + inert when not shown
               └ composerControls (a second instance, same bar)
```

The controls bar is rendered **twice** — once in the footer and once as the inline
resting row — and only one is visible at a time. `attachExpandedComposerControls` and
`attachRestingComposerControls` measure both so the overflow menu can decide how many
blocks fit.

### ComposerControlsBar

```
showProviderUnavailable
  → one ComposerControl button, shrink-0, data-chat-provider-unavailable="true"
      CircleAlertIcon size-4 (16px)
      label: "Open provider settings" when a setup instance exists,
             else "No provider available" (and the button is disabled)
otherwise
  ├ ComposerModelPicker      → panel-model-picker.md
  ├ restingBlockDefs         → currently just the `mode` block
  │     (ComposerFooterModeControls), each wrapped in
  │     `flex w-max min-w-max shrink-0 items-center gap-1`
  │     with data-resting-block={id} and
  │     data-composer-block-icon-only="true"|"false"
  └ div data-resting-controls-overflow  min-w-0 shrink-0
      └ CompactComposerControlsMenu
```

Hiding is done by **measurement, not media query**. The last
`restingHiddenBlockCount` blocks get `pointer-events-none invisible absolute`, and the
last `iconOnlyBlockCount` blocks hide their `[data-composer-control-label]` (also
`invisible absolute`, with `w-max max-w-none`) and reveal
`[data-composer-control-compact-icon]`. Both the overflow container and every hidden
block are `aria-hidden` and `inert`, so the layout can keep measuring them without
their being reachable. `resolveComposerControlsOwnership` decides
`accessDisplay`, `showModeBlock`, `overflowShowsPermissions` and
`pickerOwnsModeShortcut` from whether the access mode matches the default, whether the
controls are collapsed, and the measured hidden count.

Control size is `"xs"` when collapsed, `"sm"` when expanded. The model trigger is
`min-w-13` (52px), plus `shrink text-xs!` when collapsed. The instance indicator's
background is `color-mix(in srgb, var(--chat-composer-glass-surface) var(--glass-opacity),
transparent)` when collapsed and `var(--contrast-input)` when not. Popup alignment
flips: `start` when collapsed, `end` when expanded, because the trigger grows away from
that edge as its model or effort label changes.

### ComposerFooterPrimaryActions

The send button:

```
button  type = "submit", or "button" in the resume state
  relative isolate flex h-9 w-9 (36px) sm:h-8 sm:w-8 (32px)
  items-center justify-center overflow-hidden rounded-full shadow-xs
  transition-all duration-150
  enabled: cursor-pointer, inset-shadow-control-highlight, hover:scale-105
  active:  inset-shadow-control-pressed, shadow-none
  disabled: pointer-events-none shadow-none hover:scale-100
  normal fill:  bg-message-action text-message-action-foreground
                enabled:shadow-message-action/24 hover:bg-message-action-hover
                disabled:bg-foreground/12 disabled:text-muted-foreground
  stage-backdrop variant: bg-transparent text-white, enabled:shadow-black/24,
                hover:brightness-110, disabled:opacity-64, with a
                StageBackdropButtonArt layer at `absolute inset-0 -z-10`
```

Icon by state, in this precedence: `Spinner size="sm"` while busy or held →
`PlayIcon size-4 fill-current` when resuming → `CheckIcon size-4` when editing a
queued message → `ListPlusIcon size-4` when running and queuing →
`CornerUpRightIcon size-4` when running (steer) → otherwise a 14×14 inline up-arrow
(`M7 11.5V2.5M7 2.5L3 6.5M7 2.5L11 6.5`, stroke width 1.8, round caps and joins).

Disabled when busy or held, when send is disabled, when the environment is
unavailable, or when there is nothing to send and no resume available. A click while
`stopPhase === "landed"` is swallowed.

The stop button, shown while a turn can be interrupted:
`flex shrink-0 cursor-pointer items-center justify-center rounded-full
bg-destructive/90 text-white shadow-xs shadow-destructive/24
inset-shadow-control-highlight transition-colors duration-150 hover:bg-destructive
active:inset-shadow-control-pressed active:shadow-none
disabled:cursor-default disabled:opacity-64 disabled:hover:bg-destructive/90`,
`size-8` (32px), `sm:size-7` (28px) inside a pending action, else `size-8` throughout.
Its glyph is a 12×12 `rect x=2 y=2 w=8 h=8 rx=1.5` in `currentColor`. Disabled while
`stopPhase === "pending"`.

The compact-before-send toggle (only when `compactBeforeSendTokens` is non-null and the
toggle is not hidden) wraps both in
`div data-chat-composer-compact-send="true" class="flex items-center gap-2"`, with a
button `flex h-7 (28px) shrink-0 cursor-pointer items-center gap-1.5
rounded-(--control-radius) (8px) px-2 font-medium text-base text-foreground/80
tabular-nums hover:bg-accent hover:text-foreground focus-visible:ring-2
focus-visible:ring-inset focus-visible:ring-ring disabled:opacity-64 sm:text-sm
aria-pressed:bg-accent/60 aria-pressed:text-foreground`, icons forced to
`size-4 text-muted-foreground`. It holds a `Minimize2Icon`, the word
`Compact` or `Keep` (hidden under the container query
`@max-[480px]/composer-surface`), and the token count in `text-muted-foreground`.
`aria-pressed` is `!keepFullHistory`.

## Visible strings (verbatim)

Placeholders, by precedence:

| condition | placeholder |
| --- | --- |
| approval pending, feedback supported | `Send feedback to decline this request` |
| approval pending, no feedback | `Send a message to decline and redirect the agent` |
| pending question, choices only | `Choose an option above` |
| pending question, no options | `Type your answer` |
| pending question with options | `Type your own answer, or leave this blank to use the selected option` |
| no project chosen yet | `Choose a project above to start a thread` |
| no provider enabled | `Enable a provider in Settings to send a message` |
| a prompt suggestion is offered | the suggestion text, with a `⇥ Tab` hint |
| default | `Ask anything. @ files, $ skills, / commands` |

Collapsed mobile placeholder: `Enable a provider in Settings` when no provider is
available, else `Ask anything...`.

Other strings:

| string | where |
| --- | --- |
| `Expand composer` | collapsed-mobile prompt button aria-label |
| `Message {title}` | editor aria-label on a thread (switching threads lands focus here, so the label names the thread) |
| `Message` | editor aria-label with no thread |
| `Use suggested prompt` | the `⇥ Tab` hint button's aria-label |
| `Live transcription` | the speech preview's aria-label |
| `Finding pull request...` | sr-only status, `#` trigger loading |
| `Searching workspace skills...` | sr-only status, `$` / `/` trigger loading |
| `Searching workspace files...` | sr-only status, `@` trigger loading |
| `Open provider settings` / `No provider available` | the provider-unavailable control |
| `Replying to` | reply banner title |
| `Replying to {titles}` | reply banner title when replying to subagents (comma-joined) |
| `Cancel reply` | reply banner dismiss label |
| `Switch to {mode}` | the managed-runtime-mode banner's action |
| `Loading thread context…` | a thread-context chip still resolving |
| `Preparing voice input` | dictation startup |
| `Open composer to compact and send` | collapsed mobile, compaction pending |
| `Send message` | generic send label |

Send-button labels (`submitLabel`), by precedence: `Resume thread` → `Update queued
message` → `Compact and send` → `Queue message` → `Steer message` → `Submit message`.

Send-button statuses (`submitStatus`), which replace the label when present:
`Environment disconnected` → `Sending when ready` → the caller's
`sendDisabledReason` (see `panel-chat-view.md` for that list) → `Preparing worktree` →
`Updating queued message` / `Submitting message`.

Send tooltip: the status if any; else `Summarize {tokens} tokens of history, then send`
when compacting; else, while running and steerable,
`Click to steer, {⌘|Ctrl}-click or {shortcut} to queue` /
`Click to queue, {⌘|Ctrl}-click or {shortcut} to steer` (the `or {shortcut}` clause is
dropped when no alternate shortcut is bound); else the label. The modifier glyph is
`⌘` on macOS and `Ctrl` elsewhere.

Stop button: `aria-label` `Stop generation`, or `Stopping` while pending; tooltip
`Interrupt`, or `Stopping…` while pending.

Compact toggle: `aria-label` `Compact {tokens} tokens of history before sending`;
tooltip two lines — `Next send keeps all {tokens} tokens.` /
`Next send compacts {tokens} tokens first.` then `Click to compact first` /
`Click to keep full history`.

Failure and validation strings:

| string |
| --- |
| `Select at least one model.` |
| `Still bringing attached context into this message.` |
| `Send again once its chip resolves.` |
| `The composer is busy; try again once it is ready.` |
| `This server does not support file attachments.` |
| `Update this server to send files with question answers` |
| `This thread exceeds the attachment size limit. Try a shorter thread.` |
| `Unable to add thread` / `Unable to read the dropped thread` |
| `Unable to add folder` / `Couldn't open the folder picker` / `Couldn't get the path of "{name}"` |
| `Folders can only be referenced on a server running on this computer` |
| `Type the folder path with @ instead.` |
| `Unable to add to chat` |
| `Answer or dismiss the question first, then add it to chat.` |
| `Terminal output can't be added to a question answer.` |
| `Snapshot is no longer available.` / `The snapshot is not ready to copy.` |
| `Attach the interrupted file again or remove it` / `Attach the interrupted files again or remove them` |
| `Check that its environment is connected and up to date, then try again.` |

## States

**Collapsed on mobile.** `data-chat-composer-mobile-collapsed="true"`; the body is
`hidden`, a one-line prompt preview row takes its place, and the footer is dropped
entirely unless dictation is running. Tapping the preview expands it; the expansion is
a view transition (`MOBILE_COMPOSER_VIEW_TRANSITION_NAME`, and
`MOBILE_DRAFT_HEADLINE_VIEW_TRANSITION_NAME` for the hero headline).

**Resting (not focused, nothing typed).** Controls move from the footer to the inline
resting row at `absolute bottom-2 inset-x-4`, at `text-muted-foreground/70` with every
button forced to `text-xs`. The footer row is gone. Focus inside the *resting control
scope* does not count as focusing the composer (`isInsideRestingComposerControlScope`),
so opening a control menu does not expand the composer.

**Focused / has content.** The footer row appears with the full-size controls and the
primary actions.

**Drag over.** `bg-accent/45` plus a 1px inset `ring-primary/70`, driven either by
`isDragOverComposer` or by an ancestor's `data-thread-context-over`.

**Project not chosen.** The whole surface is `opacity-75` and the editor is disabled.

**Held send.** The body wrapper drops to `opacity-65`; `Escape` on the form cancels the
hold; the send button shows a spinner with `aria-busy`.

**Pending approval / pending question.** The top drawer takes the space above the
composer (`ComposerPendingUserInputPanel` inside an `info` banner). While a *blocking*
top drawer is up, `shelfItems` is filtered down to the held-send banner and
environment banners of `error`/`warning` variant only — "an open question owns the
space above the composer; only a machine problem stays beside it". A choice-only
question disables the editor and sets `workspaceUnavailable`.

**Dictation.** When dictation takes the footer, the attach button and the whole
footer-controls div are `hidden`, and the compact toggle is suppressed. The live
transcript panel appears above the footer. `Esc` cancels; the finish shortcut is
`composer.dictation`'s label.

**Suggestion offered.** The placeholder shows the suggestion, with a
`pointer-events-auto ml-2 inline-flex rounded align-[1px]` button holding
`<Kbd variant="outline">⇥ Tab</Kbd>`; hovering it brightens the kbd to
`text-foreground`. The placeholder itself ignores pointer events so clicks reach the
editor — only that hint opts back in.

**Command menu open.** `@`/`$`/`/`/`#` triggers open `ComposerCommandMenu` in a
deferred layer anchored to the composer body; the stash menu uses the same layer with
`canOverflowTop`. An sr-only `role="status"` announces the loading or empty state.

## Interactions and keyboard

| key | command | when |
| --- | --- | --- |
| `Enter` | send (per the `sendShortcut` setting) | editor focused |
| `Mod+Enter` | `composer.sendAlternate` | composer focused and a turn is running |
| `Mod+Enter` | `composer.sendBackground` | composer focused on a draft route |
| `Mod+Alt+Enter` | `composer.sendBackground` | composer focused on a draft route |
| `Mod+Alt+Enter` | `composer.sendAndNewThread` | composer focused, not a draft route |
| `Mod+Shift+Enter` | `thread.steerQueuedMessage` | not terminal focus |
| `Alt+ArrowUp` | `thread.editQueuedMessage` | composer focused |
| `Mod+S` | `composer.stash` | not terminal focus |
| `Mod+Shift+D` | `composer.dictation` | not terminal focus |
| `Mod+Shift+H` | `composer.host` | not terminal focus |
| `Mod+Shift+E` | `composer.effort` | not terminal focus |
| `Mod+Shift+A` | `composer.mode` | not terminal focus |
| `Mod+Shift+X` | `composer.workspace` | not terminal focus |
| `Mod+Shift+G` | `composer.branch` | not terminal focus |
| `Mod+Shift+L` | `composer.previousWorktree` | not terminal focus |
| `Escape` | cancel a held send | a send is held and nothing else claimed the key |
| `Tab` | accept the offered prompt suggestion | a suggestion is offered |

`composer.effort` and `composer.mode` are owned by the model picker when
`pickerOwnsModeShortcut` is true (the mode block has been pushed into the overflow),
otherwise by the mode control. Shortcut labels are resolved with a context object
(`terminalFocus`, `terminalOpen`, `modelPickerOpen`, `composerFocus`,
`draftThreadRoute`, `turnRunning`, `composerRequiresModifier`), so the same command can
print a different chord in different states.

IME composition is checked (`isComposing`) before `Escape` and before any
submit-on-Enter path. Pointer-down on the send and stop buttons is prevented on mobile
(`preserveComposerFocusOnPointerDown`) so the keyboard does not dismiss.

Middle-click paste is cancelled by `ChatView`, not here.

## Data

| RPC tag | used for |
| --- | --- |
| `dispatchCommand` | every send, steer, queue, resume, interrupt, queued-message edit, approval answer and user-input answer |
| `launchThread` | promoting a draft when the first message is sent |
| `subscribePromptSuggestion` | `offeredPromptSuggestion` |
| `searchThreads` / `getThreadTitles` | the `#`/thread mention menus |
| `searchThread` | in-thread context search for mentions |
| `getWorktreeThreadIds`, `getThreadFamily` | worktree and family pickers in the controls |
| `stopWorkflow` / `forceStopThread` | the stop button, by phase |
| attachment upload endpoints | images, files, folder references |

Fields read off the active thread: `title`, `runtime.activeRunId`, `modelSelection`,
`environmentId`, `id`. Settings read: `composerRichTextEnabled`, `sendShortcut`,
`effortDisplay`, `wordWrap` (for code in the preview), the dictation settings.
Draft state comes from `composerDraftStore` keyed by `composerDraftTargetKey`
(`replyTo`, images, files, terminal contexts, preview annotations, review comments,
thread contexts, environment contexts, the stash queue).

Local command parsing: `composerRunsDraftLocally` decides whether the typed text is a
client-side command (side chat, usage limits, codex feedback, fresh session) rather
than a message to send; `parseCodexFeedbackCommand` handles `/feedback`, which runs
locally even with a pending reply, so the reply banner stays up.

## Checklist for a screenshot reviewer

1. The composer card is the same 736px lane as the timeline, with a 16px radius.
2. Body padding is 16px left/right, 14px top (16px at ≥640px), 8px bottom.
3. Resting state: no footer row, controls sit inline 8px from the bottom and 16px from
   each side, muted to 70% and sized `xs`.
4. Focusing the editor swaps to the footer row with `sm` controls and the primary
   actions at the right.
5. Opening a control's menu from the resting row must **not** expand the composer.
6. Narrowing the window drops control labels to icons, then moves whole blocks into the
   overflow menu — measured, not at a breakpoint; nothing may clip or wrap.
7. Send button is a 36px circle (32px at ≥640px) filled `--message-action`, growing 5%
   on hover, with the up-arrow glyph; disabled it is `foreground/12` with muted icon.
8. While a turn runs, the icon becomes a corner-up-right arrow (steer) or a list-plus
   (queue), and a 32px `destructive/90` square-stop circle appears beside it.
9. Default placeholder reads exactly `Ask anything. @ files, $ skills, / commands`.
10. A suggested prompt shows an outlined `⇥ Tab` chip after the placeholder, and only
    that chip is clickable.
11. A pending question pushes an `info` drawer above the card and the card's own glass
    switches off at the seam (no double border).
12. The compact-before-send chip is a 28px pill at 8px radius whose word disappears
    under a 480px composer width, leaving the icon and the token count.
13. Dragging a file over the card tints it `accent/45` with a 1px `primary/70` inset
    ring.
14. Holding a send fades the body to 65% and the button shows a spinner; `Escape`
    cancels.
15. On a narrow viewport the composer collapses to one truncated line with a 32px send
    circle, and tapping it expands with a view transition.
16. The live transcript box is 128px tall at most, scrolled to the bottom, with
    tentative text in muted colour.
