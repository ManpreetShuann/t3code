# settings-scheduled-tasks

Shell, section/row geometry, scope rules: [settings.md](settings.md). Pixels,
dialog chrome and control primitives: [TOKENS-B.md](TOKENS-B.md). The one row
title can be re-extracted with `python3 -I
native/rust-rewrite/tools/settings_rows_b.py --page /settings/scheduled-tasks`.

## Original files read

- `apps/web/src/routes/_chat.settings.scheduled-tasks.tsx` (14 lines: validates
  the search params, renders `<ScheduledTasksSettings {...search} />`)
- `apps/web/src/components/settings/ScheduledTasksSettings.tsx` (2396 lines, the
  whole page, its two dialogs and every subcomponent)
- `apps/web/src/components/settings/scheduledTasksSettings.logic.ts` (draft
  state, schedule labels, delivery labels, validation)
- `packages/client-runtime/src/scheduledTaskWebhook.ts` (filter operators,
  default webhook prompt, age parsing)
- `packages/client-runtime/src/webhookAddress.ts` (URL and its note)
- `packages/contracts/src/scheduledTask.ts` (`MIN_SCHEDULED_TASK_INTERVAL_MS`
  60000, `MAX_WEBHOOK_DELIVERY_AGE_MINUTES` 1440, `MAX_WEBHOOK_FILTERS` 16)
- `apps/web/src/components/settings/EnvironmentRow.tsx`,
  `SettingsGroup.tsx`, `settingsScopeAxis.ts`
- `apps/web/src/components/settings/ScheduledTasksSettings.browser.test.tsx`
  (confirms the strings and the disabled states below)

Route path: `/settings/scheduled-tasks`. Search params: `?environmentId=<id>`
and `?taskId=<id>`; both optional, validated by
`validateScheduledTasksSearch`. A `taskId` opens that task's editor dialog once,
the first time the task loads, and closing the editor strips `taskId` from the
URL with a `replace` navigation.

This page is **environment data**, not a settings store: every row comes from
an RPC per environment, so it has real loading, empty and error states, which
most settings pages do not.

## Component tree

```
SettingsPageContainer (max-w 896, px 20/24, pt 24, pb 48, 32px gaps)
└ SettingsSection id="scheduled-tasks" title "Scheduled tasks" variant="plain"
    header right: Button xs ghost-muted  [+ 12px] "New task"
    body, one of five:
    ├ scope unavailable  → nested SettingsSection "Unavailable selection"
    │                       with one row whose title is the scope's message
    ├ no environments    → Empty  (Clock3 icon tile)
    ├ >1 environment     → ScheduledTaskEnvironmentList   (one flat group)
    ├ exactly 1          → ScheduledTaskEnvironmentSection (per environment,
    │                       32px apart)
    └ (loading inside either of the last two → ScheduledTaskRowsSkeleton)
overlays
├ ScheduledTaskEditorDialog    max-w 576 (`max-w-xl`), pointer dismissal off
└ WebhookDeliveriesDialog      max-w 672 (`max-w-2xl`)
```

The section uses `variant="plain"`, so there is no card around the body; the
multi-environment list supplies its own `SettingsGroup`.

## The list

### More than one environment in scope (`ScheduledTaskEnvironmentList`)

One `SettingsGroup` (grouped: radius 12, 1px `--border/60`, `--card/40`). Inside,
for each environment that has at least one matching task, a block whose children
are divided by 1px `--border/50`:

- `EnvironmentRow` — the machine icon for
  `resolveEnvironmentMachineKind(serverConfig)`, the environment's primary
  label, and a subtitle of up to two truncated lines: the secondary label (only
  when it differs from the transport label) then the transport label. On the
  right: a `ConnectionStatusDot` whose tooltip is the connection status title,
  then that same title as `text-xs --muted-foreground`.
- then one `ScheduledTaskRow` per task, in the order the RPC returns them.

Below the populated blocks, in this order:

1. **Linked task missing** — when `taskId` is set, that environment's tasks
   loaded without error, and no task matches: a `SettingsRow` with
   `role="status"`, title **"Task unavailable"**, description **"This task was
   deleted or belongs to a different project. Check your project filter."**
2. **Skeleton** — while any connected environment is still loading *and* no
   environment yet has tasks to show.
3. **No tasks at all** — when every loaded environment returned zero matches
   and nothing is still loading: a `SettingsRow` titled **"No scheduled
   tasks"**, description **"No tasks match this environment and project
   selection."**
4. **Scope summary lines** — up to four truncating `role="status"` paragraphs,
   px 12 (`sm:` 16), py 10, `text-xs --muted-foreground`, each with a shared
   tooltip carrying its full text. They are emitted in this fixed order with
   the environment labels joined by `", "`:
   - `Not connected: <labels>` — each label is `<name> (<connection status>)`
   - `Loading scheduled tasks on <labels>` — suppressed while the skeleton shows
   - `Could not load scheduled tasks: <labels>` — each is `<name>: <error>`
   - `No tasks on <labels>` — only for empty environments when at least one
     other environment has tasks

### Exactly one environment (`ScheduledTaskEnvironmentSection`)

A `SettingsSection` with `hideTitle` (the environment label stays for screen
readers) and a 14px machine icon, wrapping a grouped card with one of:

- not connected: row **"Environment disconnected"** /
  **"Reconnect `<label>` to view its scheduled tasks."**
- query error: row **"Could not load scheduled tasks"** with the error as the
  description
- still loading: `ScheduledTaskRowsSkeleton`
- loaded: the same "Task unavailable" row when a `taskId` does not match, then
  either the **"No scheduled tasks"** row or one `ScheduledTaskRow` per task

### Skeleton (`ScheduledTaskRowsSkeleton`)

`role="status"`, `aria-label` **"Loading scheduled tasks…"** (U+2026). Two rows
divided by 1px `--border/50`, each `px 12 (sm:16) py 12`, `justify-between`,
gap 12:

- left column, 8px gaps: pill 16x160, pill 12 x 100% capped at 384, pill 12x192
- right cluster, gap 8: pill 20x36 (the switch), block 28x28 (the menu button)

### A task row (`ScheduledTaskRow`)

A `SettingsRow` whose parts are:

- **title** — the task's `title`, verbatim.
- **description** — the task's `prompt`, clamped to two lines.
- **status** — a wrapping 8px-gap row:
  1. `<schedule label> · <state>`, where the state is, in order of precedence,
     `task.blockedByPolicy` (the server's own sentence), **"Paused"** when
     disabled, **"Listening"** for a webhook task, `Next run <relative>` when
     `nextRunAt` is set, else **"Not scheduled"**.
  2. a run-status `Badge`, omitted when `lastRunStatus` is `never`:
     "Running" (`info`), "Succeeded" (`success`), "Failed" (`error`).
  3. a link to the bound thread, when `threadId` is set and the thread mode is
     not `new_thread`: the thread title trimmed, or **"Open thread"**; max-w
     256, underlined with a 2px offset, hover `--foreground`; navigates to
     `/$environmentId/$threadId`.
  4. `lastRunError`, in `--destructive`, when present.
- **control** — gap 8:
  - `Switch`, `aria-label` `Enable <title>`, checked from `task.enabled`.
  - `Button icon-sm ghost` with a 16px `MoreHorizontal`, `aria-label`
    `Actions for <title>`. Its menu, aligned to the end:
    **"Edit"** (`Pencil`), then **"Deliveries"** (`Inbox`) for a webhook task
    or **"Run now"** (`Play`) otherwise, a separator, then **"Delete"**
    (`Trash2`).

Both the switch and the menu button are disabled while a command on this row is
in flight and whenever `upsertScheduledTask.permissionAtom` is false.

**Schedule label** (`scheduleLabel`), resolved against the device's timestamp
format, the environment's time zone and `nextRunAt`:

| schedule | label |
| --- | --- |
| webhook | "On webhook" |
| once | `Once, <formatted date and time>` |
| interval, whole minutes | `Every <n> min` |
| interval, otherwise | `Every <n> sec` |
| fixed, 0 or 7 weekdays | `Daily at <time>` / `Daily at <time> <zone>` |
| fixed, exactly Mon–Fri | `Weekdays at <time>` / `Weekdays at <time> <zone>` |
| fixed, other | `<Mon, Wed> at <time>` / `… at <time> <zone>` |

The zone suffix is dropped when the environment reports the device's own zone.

**Relative run labels** (`ScheduledRelativeLabel`) tick once a minute:
`null` → "Not scheduled"; in the past → the app's relative-time label; under 2
minutes ahead → "in under a minute"; under an hour → `in <n>m`; under a day →
`in <n>h`; else `in <n>d`.

**Delete confirmation.** Two lines: `Delete "<title>"?` then **"This cannot be
undone."**, destructive variant; the browser `confirm()` is the fallback. On a
failed toggle, run or delete the page raises an error toast titled **"Could not
update scheduled task"** with the failure text as its description.

## The editor dialog

`max-w-xl` = 576px. Pointer dismissal is off so a stray outside click cannot
discard the draft; Escape and Cancel still close it, and neither works while a
save is in flight. The whole body is a `fieldset` disabled during a save.

Header: title **"New task"** or **"Edit task"**; description **"Run a prompt
automatically on an interval, at a fixed time, once at a set date, or when a
webhook is called."**

Panel, top to bottom. Every labelled block is a `Field`: a `Label` row with the
label on the left and an optional 11px `--muted-foreground/80` hint on the
right, then the control, 6px below.

1. **"Reconnect this environment before saving."** — `text-sm --destructive`,
   only while the chosen environment is not connected.
2. **Runs on** — `Select sm`, every connected environment, each item showing a
   machine icon, its label, and its truncated secondary label (max-w 288,
   text-xs) underneath. Disabled when editing an existing task. The trigger
   falls back to **"Unavailable environment"**. Switching environments unbinds
   the thread and resets the project, model, base ref, origin flag and checkout
   path.
3. The list query's error, as `text-sm --destructive role=status`.
4. **"This scheduled task no longer exists."** — `text-xs --destructive
   role=status`, when the task being edited has vanished from the list.
5. **Name** — `Input`, placeholder **"e.g. Check for Sentry issues"**.
6. **Destination** (`ScheduledTaskDestination`) — see below.
7. A two-column grid (one column below `sm`, gap 12):
   - **Project** — `Select sm`, placeholder **"Select a project"**. Pinned
     projects first; the chosen project stays listed even once archived. An item
     adds the truncated `workspaceRoot` (max-w 288, text-xs) when another
     project shares its title.
   - **Workspace** — `Select sm`: **"Create a new worktree"**, **"Use the
     project checkout"**, **"Use a specific checkout"**.
8. **Base branch** — only for `worktree`: a `WorktreeBaseBranchPicker` with the
   project's `workspaceRoot` as its cwd, plus its own start-from-origin
   control. While the project's branches are still loading the value shows
   empty and saving is blocked, so an automatic base never saves as `main` by
   accident.
9. **Checkout path** — only for `existing_worktree`: `Input`, placeholder
   `/path/to/checkout`; a pasted path is normalised by `resolvePastedPath`.
10. **Prompt** — `Textarea`, max-h 256 with its own scrollbar, placeholder
    **"What should the agent do each time this runs?"**
11. **Model** — a wrapping 6px-gap row with the composer's own
    `ProviderModelPicker` and, for an unbound task with a resolved selection, a
    `TraitsPicker`. Both use `SETTINGS_PICKER_TRIGGER_CLASSNAME`. The picker is
    disabled once the task is bound to a thread, because a bound run uses the
    thread's current model, and then it shows that thread's model instead of the
    draft's.
12. **Schedule** — see below.
13. **Enabled** — a `justify-between` row, gap 16: label **"Enabled"** with the
    description **"Disabled tasks stay saved but do not run."**, and a `Switch`
    on the right.

Footer: `Cancel` (`outline sm`, disabled while saving) then the primary
**"Create task"** / **"Save task"**.

### Destination

Label **"Destination"**. On a server that advertises
`scheduledTaskThreadModes`, a `Select sm` comes first:

| value | label |
| --- | --- |
| `new_thread` | "New thread each run" |
| `continue` | "One thread, continuing the conversation" |
| `fresh_session` | "One thread, fresh session each run" |

Below it, unless the mode is `new_thread` on a thread-mode server, a `Combobox`
whose trigger is an `outline sm` button, full width, `justify-between`: a 14px
`MessageSquare` in `--muted-foreground`, the truncated current label, and a
14px `ChevronDown`. The label is the bound thread's trimmed title, or
`Thread <id>` when the title is empty, or **"New thread each run"** /
**"Started by the first run"** when nothing is bound.

The popup is 320px wide, anchored bottom-start: a search input with
`aria-label` **"Search threads"** and placeholder **"Search all threads..."**
(three ASCII dots), an empty line **"No threads found."**, and a list capped at
288px. With no query the first item is the synthetic **"New thread each run"**
row, then the currently bound thread, then the project's threads; an item with
no title reads **"Untitled thread"**. Typing searches titles only, inside the
chosen project, and mounts older settled threads that the live shells omit.
Closing the popup clears the query.

Underneath, `text-sm --muted-foreground`, the mode's own sentence:

| state | sentence |
| --- | --- |
| `new_thread` | "Each run starts a new thread with the workspace and model below." |
| `continue`, nothing bound | "The first run starts a thread with the workspace and model below. Later runs continue that conversation." |
| `fresh_session`, nothing bound | "The first run starts a thread with the workspace and model below. Later runs post there, each in a fresh session without earlier runs' context." |
| `continue`, bound | "Each run continues this conversation, in its workspace and with its current model." |
| `fresh_session`, bound | "Each run starts a fresh session in this thread, without earlier runs' context." |

Any mode other than `new_thread` adds a second line: **"Deleting the thread also
deletes this task."**

### Schedule

A legacy sub-minute interval shows **"This task uses a legacy interval below one
minute. Saving updates it to at least one minute."** (`text-sm
--muted-foreground role=status`) above the picker.

A wrapping `justify-between` row holds the **"Schedule"** label and a
`ToggleGroup` with `aria-label` **"Schedule type"**: **"At a time"**,
**"Once"**, **"Every interval"**, **"On webhook"**. "Once" appears only where
the environment advertises `oneTimeSchedules` or the task already uses it. "On
webhook" is disabled when an administrator denies `webhookTasks` and the draft
is not already a webhook task. Switching to "Once" with an empty date fills the
next whole hour; switching to "On webhook" with an empty prompt fills
`Handle this webhook:\n{{body}}`.

A webhook denial renders a `ManagedNotice`: the denial sentence alone, or, when
the draft *is* a webhook task, `<denial> Switch this task to a time or an
interval, or turn it off, to save it.`

**At a time.** A wrapping 12px row: label **"Run at"**, a 128px `time` input,
the environment's zone label when it differs from the device's, then the word
**"on"** (`text-xs --muted-foreground`), then a multi-select outline
`ToggleGroup sm` with `aria-label` **"Days to run"** holding the seven weekday
toggles in Monday-first order — labels **Mo Tu We Th Fr Sa Su**, each with the
locale's full weekday name as its `aria-label`. The last selected day cannot be
cleared.

**Once.** Label **"Run on"** and a 224px `datetime-local` input.

**Every interval.** Label **"Run every"**, a 96px `number` input (min 1), then
"minute"/"minutes" in `text-xs --muted-foreground`.

**On webhook.** Hidden entirely when the policy denies webhooks *and* the task
is enabled; a disabled task keeps its fields reachable so it can be fixed.
Otherwise, in order:

1. **Webhook URL** (`WebhookEndpointField`). Before the first save: **"The URL
   appears after you save."** (`text-sm --muted-foreground`). After it: a
   read-only `Input` with `aria-label` **"Webhook URL"** that selects its own
   text on focus, a `Copy` button (`outline sm`, 16px `Copy` icon, label
   **"Copy"** flipping to **"Copied"**, disabled when the address is not a URL),
   and a **"Rotate"** button (`outline sm`, disabled without the rotate
   permission). Rotating confirms with `Rotate this webhook URL?` /
   **"The current URL stops working."** and raises **"Could not rotate webhook
   URL"** on failure. The note below, `text-xs --muted-foreground`, is one of:
   - no HTTP base URL: "Link this environment to T3 Connect for a public URL."
     (and the path alone is shown, not copyable)
   - loopback host: "Only this computer can call this address. Link T3 Connect
     for a public URL."
   - any other host: "Works wherever this environment's address is reachable,
     for example over Tailscale or your own proxy. Link T3 Connect for a public
     URL."
   - a public Connect URL: no note, and then a delivery-mode line instead —
     "Held for up to 24 hours while this environment is offline." or
     "Forwarded live. Requests fail while this environment is offline." with the
     underlined link **"Change in Sharing & access"** to `/settings/access`.
2. `text-xs --muted-foreground`: "Each request runs the prompt. Use
   `{{body.path}}`, `{{headers.name}}`, `{{query.name}}`, `{{body}}` or
   `{{request}}` in the prompt; only what it names reaches the agent."
3. **Skip requests older than** (hint **"minutes, optional"**) — `number`
   input, min 1, max 1440, placeholder **"Run every request"**.
4. **Filters** (`WebhookFiltersField`) — a `justify-between` header: the label
   **"Filters"** with the description "Run only when every filter matches.
   Other requests are logged as filtered. Separate “is one of” values with
   commas; a value can't contain a comma." (curly quotes), and an `outline sm`
   **"Add filter"** button with a `Plus` icon, disabled at 16 filters. Each
   filter is two stacked 8px rows: a path `Input` (placeholder `body.action`,
   `aria-label` `Filter <n> path`) with a `ghost icon-sm` `Trash2`
   (`aria-label` `Remove filter <n>`); then a 176px `Select sm` (`aria-label`
   `Filter <n> test`) with the options **equals**, **does not equal**, **is one
   of**, **starts with**, **exists**, and a value `Input` (`aria-label`
   `Filter <n> value`, placeholder `opened` or, for "is one of",
   `opened, reopened`) that disappears for **exists**.
5. **Duplicate request key** (hint **"template, optional"**) — `Input`,
   placeholder `{{headers.delivery-id}}`; then "Requests with the same key run
   only once within 7 days."
6. **Coalesce key** (hint **"template, optional"**) — `Input`, placeholder
   `{{body.id}}`.
7. **Coalesce window** (hint **"seconds, 10–3600"**, en dash) — `number` input,
   min 10, max 3600, placeholder `120`; then "Coalescing runs the latest payload
   once when the window from the first delivery closes. Empty keys run
   normally."
8. **Require signature** — a `justify-between` row: label **"Require
   signature"** with the description "Reject requests without a valid HMAC-SHA256
   signature of the body.", and a `Switch`. Switched on, a two-column grid
   appears: **Header** (default `x-hub-signature-256`), **Prefix** (default
   `sha256=`, placeholder **"None"**), **Encoding** (`Select sm`, `hex` /
   `base64`, shown verbatim and untranslated), **Secret** (`type=password`,
   `autocomplete=off`, placeholder **"Unchanged"** when a secret is already
   stored, else **"Shared secret"**).

## The deliveries dialog

`max-w-2xl` = 672px. Title **"Deliveries · `<task title>`"**, description
**"Recent requests to this task's webhook URL."**

**List view.** `text-sm --muted-foreground` **"Loading deliveries…"** while
loading, **"No requests yet."** when empty, else a list divided by 1px
`--border`. Each row is a full-width button, hover `--accent/40`, py 8, wrapping
with 8px gaps: an outcome `Badge`, the HTTP method, the relative received time
in `--muted-foreground`, the filter reason for a filtered delivery, and
`<n> empty placeholder(s)` when any were empty.

Outcome labels and badge variants:

| outcome | label | variant |
| --- | --- | --- |
| `accepted` | "Ran" | success |
| `accepted` with a pending window | "Opened window" | warning |
| `dispatch_failed` | "Run failed" | error |
| `rejected_signature` | "Bad signature" | error |
| `duplicate` | "Duplicate" | warning |
| `coalesced` | "Coalesced" | warning |
| `disabled` | "Task paused" | warning |
| `rate_limited` | "Rate limited" | warning |
| `expired` | "Too old" | warning |
| `filtered` | "Filtered" | outline |
| anything else | the outcome with `_` turned into spaces | outline |

**Detail view**, after a row is picked: **"Loading delivery…"** while it loads,
then the outcome badge, `<method> · <relative received time>`, and **"Signature
verified"** in `--muted-foreground` when it was. An error prints in
`--destructive`, or in `--muted-foreground` when the outcome is `filtered`.
Then `DeliveryBlock`s — a `Label` over a `pre` with radius 6, `--muted`
background, padding 8, `text-xs`, wrapping and breaking anywhere, max-h 256
with its own scrollbar:

- **"Prompt sent to the agent"**, or **"Scheduled run"** for a pending window;
  its body is the rendered prompt, or "Run scheduled when the window closes; no
  run started yet." / "No run was started for this request."
- `Empty placeholders: <names>` as a plain `text-sm --muted-foreground` line,
  when any were empty
- **"Headers"** — one `name: value` per line
- **"Query"** — only when present
- **"Body"**, or **"Body (truncated)"**; `(empty)` when the body is empty

Footer: **"Refresh"** (`outline sm`, disabled while the list is pending) in the
list view, **"Back"** in the detail view, then **"Done"** which closes it.

## Validation and save

`Create task` / `Save task` is disabled when the user lacks the operate
permission, while saving, when the edited task has vanished, while the
environment is disconnected, before the task list has loaded, while an automatic
base ref is still loading, and when an enabled webhook task is denied by policy.

Pressing it reports failures as error toasts (title / description):

| when | toast |
| --- | --- |
| no title, prompt, project or model | "Scheduled task is incomplete" / "Add a title, prompt, project, and model." |
| a filter fails to parse | "Invalid filter" / the parser's own message |
| once: unparseable date | "Invalid run time" / "Pick a date and time." |
| once: a clock time skipped by daylight saving | "Invalid run time" / "That time does not exist in your time zone." |
| at a time: no time | "Invalid run time" / "Pick a time." |
| age limit out of range | "Invalid age limit" / "Enter whole minutes from 1 to 1440, or leave it blank." |
| duplicate key is not a placeholder template | "Invalid webhook settings" / "Duplicate request key must contain a valid request placeholder." |
| coalesce key is not a placeholder template | "Invalid webhook settings" / "Coalesce key must contain a valid request placeholder." |
| coalesce window out of range | "Invalid webhook settings" / "Coalesce window must be whole seconds from 10 to 3600." |
| signature on with no header or secret | "Signing secret is required" / "Enter the signature header and secret." |
| interval under a minute | "Invalid interval" / "Enter an interval of at least one minute." |
| once on a server without it | "Once is not available here" / "This environment runs an older T3 Code. Update it to schedule a one-time task, or pick another schedule." |
| `existing_worktree` with no path | "Checkout path is required" / "Enter the path of the checkout to run in." |
| the RPC failed | "Could not save scheduled task" / the failure text |

A successful create stays locked until the dialog closes, so a double click
cannot create the task twice.

## Interactions and keyboard

- Nothing on this page has a global shortcut. The settings shell's own
  shortcuts still apply (`/` focuses the nav search, Escape closes the modal).
- Escape closes either dialog; it is ignored during a save.
- The destination combobox auto-highlights its first item, so Enter picks it.
- Clicking the environment row, the summary lines or a row's description does
  nothing; only the switch, the menu, the thread link and the menu's items act.
- `#scheduled-tasks` in the URL scrolls the section into view and pulses it.

## Data

| RPC tag | direction | fields |
| --- | --- | --- |
| `scheduledTasksLive` | read, live, per environment, input `{}` | `tasks[]`, `timeZone`. A task carries `id`, `title`, `prompt`, `enabled`, `schedule`, `projectId`, `threadId`, `threadMode`, `nextRunAt`, `lastRunStatus`, `lastRunError`, `blockedByPolicy`, `webhook` (`url`, `path`, `hasSecret`) |
| `upsertScheduledTask` | write, plus its `permissionAtom` for every gate on this page | `id`+`requireExisting` when editing, `title`, `prompt`, `enabled`, `schedule`, `projectId`, `threadId`, `unbindThread`, `threadMode`, `workspaceStrategy`, `modelSelection`, `runtimeMode`, `interactionMode`, `creationSource: "web"` |
| `setScheduledTaskEnabled` | write | `{ id, enabled }` |
| `runScheduledTaskNow` | write | `{ id }` |
| `deleteScheduledTask` | write | `{ id }` |
| `rotateScheduledTaskWebhookToken` | write, plus its `permissionAtom` | `{ id }` |
| `scheduledTaskWebhookDeliveries` | read | `{ id, acceptAnyOutcome: true }` → `deliveries[]` summaries |
| `scheduledTaskWebhookDelivery` | read | `{ id, deliveryId, acceptAnyOutcome: true }` → one delivery with `headers`, `query`, `body`, `bodyTruncated`, `renderedPrompt`, `missingFields`, `signatureVerified`, `pendingWindow`, `error` |
| `providersValueAtom` | read | provider instances for the model picker |
| branches (`usePaginatedBranches`) | read | base-ref suggestions for the chosen project's `workspaceRoot` |
| thread search (`useThreadSearch`, titles only) | read | destination-picker results inside one project |
| `threadFamilies.familyAtom` | read | the bound thread's row when the live shells omit it |

Writes are guarded twice: `readEnvironmentScope(environmentId,
AuthOrchestrationOperateScope)` locally, then the RPC's own permission atom.
`runtimeMode` is clamped to the administrator's ceiling before it is sent,
because a task has no mode picker and an over-ceiling mode would fail every run.

## Checklist

1. One plain section titled "Scheduled tasks" with a ghost "New task" button in
   its header, disabled when no environment permits creating one.
2. With several environments, one card listing each populated environment as a
   machine row with a status dot, then its tasks.
3. With one environment, a per-environment section whose title is hidden.
4. The loading state is two skeleton rows, not a sentence, until some
   environment has tasks.
5. Scope summary lines appear in the order Not connected / Loading / Could not
   load / No tasks on, each truncated with a tooltip.
6. A task row reads `<schedule> · <state>`, with the prompt clamped to two
   lines above it.
7. A run badge appears only after the first run, in info/success/error.
8. The row menu is Edit, then Deliveries for a webhook task or Run now
   otherwise, a separator, then Delete.
9. Delete asks twice over: the title in quotes and "This cannot be undone."
10. The editor dialog is 576px wide and an outside click does not close it.
11. The schedule toggles read "At a time", "Once", "Every interval", "On
    webhook", with Once hidden on older servers.
12. The weekday toggles start at Monday and the last one cannot be cleared.
13. The webhook URL row shows Copy and Rotate, with the right one of its three
    notes underneath.
14. Filters stack vertically: path and remove on one line, test and value on
    the next.
15. The deliveries dialog lists outcome badges and drills into one delivery with
    Back / Done in the footer.
