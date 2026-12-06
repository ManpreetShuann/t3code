# workflows

Workspace chrome and shared idioms: [work.md](work.md). Pixels, dialog chrome
and control primitives: [TOKENS-B.md](TOKENS-B.md). The right panel:
[panel-right-tabs.md](panel-right-tabs.md). The resizable pane shell this page
reuses for its side pane: [panel-preview.md](panel-preview.md).

Workflows is behind a Labs switch per server, so a connected environment with
it off says so rather than showing an empty list.

## Original files read

- `apps/web/src/routes/_chat.workflows.tsx` (route, `validateSearch`)
- `apps/web/src/components/workflows/WorkflowsPage.tsx` (457 lines, the shell,
  breadcrumb, environment picker and the five body states)
- `apps/web/src/components/workflows/WorkflowRunsView.tsx` (661 lines, the run
  list, its three tabs and two filters, the empty states)
- `apps/web/src/components/workflows/WorkflowPane.tsx` (the side pane's tab
  strip)
- `apps/web/src/components/workflows/workflowPane.logic.ts` (the pane's URL
  shape and its caps)
- `apps/web/src/components/workflows/WorkflowDefinitionEditor.tsx` (the
  Definitions view and its editor)
- `apps/web/src/components/workflows/WorkflowRunFeed.tsx` (2024 lines; this
  spec covers its header, its question cards and its two-column body, not every
  step card — see Gaps)
- `apps/web/src/components/workflows/WorkflowReferences.tsx`,
  `WorkflowThreadPane.tsx`, `WorkflowRunsAbout.tsx`
- `apps/web/src/components/workflows/useWorkflowEnvironmentIds.ts`
- `apps/web/src/components/workflows/WorkflowsPage.browser.test.tsx`,
  `WorkflowRunsView.browser.test.tsx`

Route path: `/workflows`. Search params, all validated and all written back as
explicit `undefined` when invalid so a parent route's value cannot leak
through:

| key | meaning |
| --- | --- |
| `env` | the environment the page is pinned to, trimmed to 200 characters |
| `run` | the open run's id, trimmed to 200 characters |
| `pane[]` | the side pane's tabs: `{thread, env?}` or `{kind, key}`, at most 12, each value at most 400 characters (8192 for a `url` reference) |
| `tab` | which pane tab shows; the last one when it names none |
| `definitions` | `true` shows the definition files instead of the runs |
| `file` | one definition file, kept whole (a cut name would open and save over another file) |

Opening a run or a file pins the environment into `env`, so the same address
never means another server. Switching the environment, picking a run or
changing the pane replaces the history entry; opening Definitions or a file
pushes one, so Back steps out of that level.

## Component tree

```
SidebarInset (workspace area "workflows")
└ div  relative, row, min-h 0, flex-1
  ├ main column
  │  ├ WorkspacePageHeader (1px bottom border)
  │  │  ├ WorkspaceBreadcrumb  aria-label "Workflows breadcrumb", flex-1
  │  │  │   ├ "Workflows"   h1 when current, else a muted button back to the
  │  │  │   │               runs
  │  │  │   ├ "/" separator + "Definitions"  (h1 or a muted button)
  │  │  │   └ "/" separator + the file name in font-mono, current
  │  │  ├ Select sm (max-w 288)   environment, aria-label "Environment"
  │  │  ├ file actions slot       a portal target the editor fills
  │  │  ├ Button sm outline       FileCode2 + "Definitions"
  │  │  └ PanelLayoutControls     right-panel toggle only, unavailable label
  │  │                            "Select a run first"
  │  └ body: one of six states
  └ PreviewPanelShell (only with pane tabs open)
     └ aside  aria-label "Beside the run"
        └ WorkflowPane
```

The environment Select appears only when more than one environment has
workflows on, or when the named one is away or switched off while others are
available. "Definitions" and the panel controls are hidden while editing.

## Body states

1. **Editing** (`definitions` or `file` set, and an environment to read from) —
   `WorkflowDefinitionEditor`, lazily imported so the run list never loads the
   syntax highlighter. Its `Suspense` fallback is `<p class="p-6 text-sm
   --muted-foreground" role="status">` **"Loading the editor…"**.
2. **Starting** — the same paragraph shape reading **"Loading the workflow
   files…"** while editing, else **"Loading workflow runs…"**.
3. **The named environment is away** — `WorkflowsEmpty` with the title
   `<name> is not connected` and the description **"Its workflows show again
   when it reconnects. Pick another environment to see its runs."**
4. **Workflows switched off** — `WorkflowsEmpty` titled **"Workflows are
   off"**, description "Turn them on for this server in **Settings → Labs**",
   the last part an underlined link to `/settings/labs`.
5. **No environment** — `WorkflowsEmpty` titled **"No environment
   connected"**, description **"Connect an environment to see its workflow
   runs."**
6. **Runs** — `WorkflowRunsView` for the chosen environment.

`WorkflowsEmpty` is a centred `Empty` (p 24, `min-h 0 flex-1`) with the
`Workflow` icon in an icon tile, a title and a description.

## WorkflowRunsView

```
column, min-h 0, flex-1
├ problem alert   (when a definition file is broken)
└ row, min-h 0, flex-1
  ├ list column   flex below md (xl when the pane is open); hidden once a run
  │               is open on a narrow window
  │  ├ controls   p 8, pb 4, 8px gaps
  │  │  ├ ToggleGroup  aria-label "Which runs", full width, equal thirds
  │  │  ├ Select sm    workflow filter, only with >1 workflow
  │  │  ├ Select sm    question-kind filter, only on "Needs you"
  │  │  └ trigger line text-xs --muted-foreground, px 4, for one workflow
  │  └ ScrollArea → nav aria-label "Workflow runs", p 8, pt 4
  │     ├ empty sentence, or ul of WorkflowRunListItem (2px gaps)
  │     └ "Show <n> skipped" / "Hide skipped" (xs ghost, centred, pt 8)
  └ WorkflowRunPanel → RightPanelTabs holding one surface
     └ ScrollArea → WorkflowRunFeed
```

**Problem alert** — `role="alert"`, a 1px-bottom-bordered strip on
`--destructive/4`, px 16, py 8, `text-xs`, gap 12: **"A workflow file has a
problem."** in `font-medium --destructive-foreground` followed by **"The last
version that did keeps running."**, with an `xs outline` **"Open the file"**
button. It is shown even when nothing has run, so broken workflows do not just
look missing.

**Tabs** — **"Needs you"**, **"Running"**, **"All"**. Which one opens is
`defaultWorkflowListTab`; a run named in the URL forces the tab that lists it,
falling back to Running then All, so the list never points at nothing.

**Workflow filter** — the trigger reads `All <n> workflows` or the workflow's
name; the popup starts with **"All workflows"**, then each workflow behind its
colour chip.

**Question-kind filter** (Needs you only) — the trigger reads **"All kinds"**
or `<kind label> <count>`; the popup starts with **"All kinds"**, then each
kind with its count right-aligned in `--muted-foreground` tabular. A question
with no kind is labelled **"Other"**. The pick is remembered in
`localStorage` under `t3code:workflows:question-kind`, and it holds the list on
Needs you even after the last question of that kind is answered, so the rest do
not appear in its place.

**Empty sentences** — `px 8 py 24`, centred, `text-xs --muted-foreground`:
**"Has not run yet."** for a workflow that never ran, **"No questions of this
kind wait on you."** with a kind picked, else **"Nothing waits on you."** /
**"Nothing is running."** / **"No runs yet."** per tab.

**Skipped runs** — on the All tab only, and only while a skipped run is not
itself open: a centred `xs ghost` button reading `Show <n> skipped` or **"Hide
skipped"**. A skipped run opened by its link is always shown.

### A run row (`WorkflowRunListItem`)

```
li  radius 8, --accent when current
└ button  full width, column, gap 2, radius 8, px 8, py 6, text-left,
          focus-visible: 2px inset --ring/70 ring; hover --accent/50
  ├ line 1  row, gap 6, text-xs --muted-foreground
  │   ├ WorkflowChip   the workflow's colour mark
  │   ├ workflow name  truncates, flex-1
  │   └ WorkflowStateWord   the run's state in one word
  ├ line 2  the run title, truncated, text-sm --foreground
  └ line 3  row, gap 6, text-xs --muted-foreground
      ├ what the run is at now (`workflowRunNow`), truncated
      └ the relative update time
└ subject chip row  px 8, pb 6  (only when the run has a subject)
```

`aria-current="true"` marks the current row. A run that another invoked is not
listed itself; the run it is part of stands for it, and pressing that row opens
the child when the kind filter points at it.

### The run panel

The run shown sits in the app's right panel as its one `workflow-run` surface,
`mode="inline"` when the list is beside it and `"embedded"` when it replaces
the list on a narrow window. Its width is remembered under
`t3code:workflow-run-panel-width`, default half the window. Closing it clears
`run` from the URL. Every tab action but close is a no-op, and every "add a
tab" affordance is switched off.

A link to a run this environment does not have shows `WorkflowsEmpty` titled
**"This run is not here"** with the description "This environment has no run
with that link. **Back to the runs**", the last part a button that clears
`run`.

With no runs and no workflows at all, the empty state is titled **"No workflow
runs yet"** and its description reads "A workflow ties agents, code, schedules
and questions to you into one run that survives restarts. Write one under
**Definitions**, or ask an agent to. **Read the guide**", with Definitions as a
button and the guide as an external link to
`https://github.com/pingdotgg/t3code/blob/main/docs/user/workflows.md`.

Load failures show `WorkflowsEmpty` titled **"Could not load workflow runs"**
with the query's error; the first load shows the **"Loading workflow runs…"**
paragraph.

## WorkflowRunFeed

An `article` labelled by the run's title, px 20, pt 20, pb 40.

Header, 4px gaps:

- below `md`, a `sm ghost` back button, inset 10px to the start, with an
  `ArrowLeft` and the word **"Runs"**, `aria-label` **"Back to the list of
  runs"**.
- for a child run, an underlined `text-xs --muted-foreground` button reading
  "Part of `<parent title>`".
- a row with the run title as an `h2` in `text-base font-semibold`
  (`break-words`), the state word, and, while the run has not ended, an `xs
  ghost-destructive` button with a 10px filled `Square` and the word
  **"Stop"**, `title` **"Cancel run"**, disabled without permission or while
  busy.
- a wrapping `text-xs --muted-foreground` line: the workflow chip, the workflow
  name, `·`, "started `<relative>`", `·`, `took <duration>` once it ended or
  `<duration> so far` while it runs (dropped while paused), and `·` "its
  version is no longer registered" for a retired run.
- a wrapping `ul` labelled **"What the run touched"** of reference chips, pt 6,
  gaps 6.

Body:

- every question the run asks is rendered above the steps, each in its own
  `max-w-3xl` block 16px down, so a waiting question is readable at full width
  without scrolling. The card is kept mounted whether or not the steps have
  arrived, so an answer being sent is never lost.
- with steps, a column that becomes a row at `@2xl` of the feed container: the
  `WorkflowTimeline` (a `nav` labelled **"Steps so far"**, `max(384px, 40%)`
  wide at `@2xl`) and a `section` labelled **"What happened"**, which at
  `@2xl` becomes sticky at 16px from the top with a 1px start border and 24px
  of start padding instead of its top border.
- the right section shows the picked step's card, the quick-steps card
  (**"Quick steps"**), the run's pause question, the end card, or the
  paragraph **"Nothing yet."** The end card carries a 14px `Check` in
  `--success-foreground` for a completed run, the end word, the relative end
  time, the run's detail for any other outcome, and its result lines.
- without steps: the detail error in `text-xs --destructive`, or **"Loading
  steps…"**, and for a paused run its pause question under a 1px top border.

Cancelling asks `Cancel <title>? Its agents stop and the run cannot be
resumed.` Failures raise the toasts **"Could not resume the run"** and
**"Could not cancel the run"**.

State words and "what it is at now" phrases come from `WorkflowRunFeed`'s own
tables: "waits for your approval", "starting", "working", `wakes in
<duration>`, "about to wake", "waiting", "running", "failed", `You said
<choice>`, `<who> said <choice>`, "nobody answered", `withdrawn by <by>`,
`<n> in parallel`, `<n> running`, and `<names> and <n> more` for a crowded row.

## The side pane (`WorkflowPane`)

Opened by a reference chip or a thread link on a run, it lives in
`PreviewPanelShell` — inline at `md` and above, embedded below it — with its
width under `t3code:workflow-pane-width` and a default of
`min(672, window/2)`. Its own header is `--workspace-topbar-height` tall with a
1px bottom border, ps 8, pe 8, gap 4, and is a window drag region in Electron.

```
role=tablist  aria-label "Open beside the run", scrolls sideways, 2px gaps
└ per tab  max-w 224, radius 6, text-xs
   active: --muted with --foreground; otherwise --muted-foreground,
   hover --foreground
   ├ button role=tab  gap 6, py 4, ps 8, pe 4
   │    thread tab: a 12px Bot icon then the thread's label
   │    reference tab: the reference's own label, falling back to its kind
   └ Button icon-xs ghost  X, aria-label "Close tab"
right of the strip
├ Button icon-xs ghost  Maximize2, aria-label "Open as a full thread" for a
│                        thread tab else "Open on its own page"
└ Button icon-xs ghost  X, aria-label "Close the pane"
```

The tab panel is a scrolling column holding `WorkflowThreadPane` for a thread
tab, `WorkflowReferencePanel` for a reference, or a `role="status"` paragraph
(p 12, `text-xs --muted-foreground`) reading **"This link does not say which
run this is from."**, the detail error, **"Loading…"**, or **"This run no
longer lists it."**

## Definitions and the editor

The Definitions view lists the environment's workflow files. Its own states and
strings:

- away: `WorkflowsEmpty` titled `<name> is not connected` with the same
  description as the page's, plus, inside the editor, the banner `<name> is not
  connected. What you write here stays, and saves once it is back.`
- read failure: `WorkflowsEmpty` titled **"Could not read the workflow
  files"** with the query's error
- loading: the paragraph **"Loading the workflow files…"**
- a file that defines nothing reads **"Defines no workflows"**; one that fails
  to parse reads **"Does not load"**
- **"New file"** opens a name field with `aria-label` **"File name"** and the
  placeholder `release.ts`
- deleting asks `Delete <file>? The workflows it defines can no longer be
  started.`, and reports `Deleted, but what runs has not caught up yet.`,
  **"Not deleted. Nothing changed on the server."** or **"These files do not
  fit together. What ran before keeps running."**

The editor's header status reads **"Not connected"**, **"Checking…"**,
**"Unsaved changes"**, **"Saved and running"**, or **"Read-only"** without
write permission. A file changed under you shows **"The file changed on disk
while you were editing. Saving replaces that change."** with **"Load the file
and drop my changes"**. A broken file shows **"The file on disk does not load.
The last version that did keeps running."** A save can report **"Saved, but it
does not run yet."** or **"Not saved. Nothing changed on the server."**, and a
failure lists its problems under **"Could not save"**. Leaving with unsaved
work asks **"Leave without saving? Your changes to this file are lost."**

The editor's actions are portalled into the header's file-actions slot, so they
sit beside the breadcrumb rather than inside the editor.

## Interactions and keyboard

- The page registers the same document-level right-panel handler the other
  WORK pages use (`rightPanel.toggle`, `rightPanel.close`), gated on the
  command palette, context menus and the workflows shortcut context.
- A right click on the file breadcrumb opens the file context menu, whose
  `copy-path` action copies the definition's path.
- Below `md` only one of the list and the run fits, so opening a run hides the
  list and the feed grows its own back button. With the side pane open the
  breakpoint moves to `xl`.
- Closing the run panel clears `run`; closing the side pane clears `pane` and
  `tab`.

## Data

| RPC tag | direction | fields |
| --- | --- | --- |
| `workflowsLive` (input `{}`, per environment) | read, live | `runs[]` (`runId`, `parentRunId`, `workflow`, `title`, `status`, `detail`, `startedAt`, `endedAt`, `updatedAt`, `retired`, `subject`, `pauses`), `workflows[]`, `questions[]`, `definition.problem` |
| workflow run detail / feed | read | the run's steps, beats, quick steps, references and result lines |
| workflow run resume / cancel | write | one run; failures raise the two toasts above |
| workflow question answer | write | one question's choice and reason |
| workflow definition files read / write / delete | read, write | file names, their parsed workflows and problems; the editor's save and delete |
| `useWorkflowEnvironmentIds` | read | which connected environments have workflows on in Labs |
| `primaryServerKeybindingsAtom` | read | the right-panel shortcut label |

## Gaps

`WorkflowRunFeed.tsx` is 2024 lines. This spec fixes its header, the question
card's placement, the two-column body and the end card, plus every state word
and "now" phrase it prints. The individual step cards (`FeedCard`, `CardHead`,
`Note`, `ResultLines`, `WorkflowTimeline`'s row geometry, the answer forms) are
not laid out here; a worker porting them needs `WorkflowRunFeed.tsx` and
`WorkflowReferences.tsx` directly.

## Checklist

1. The breadcrumb grows from "Workflows" to "Workflows / Definitions /
   `<file>`", the inactive levels being muted buttons.
2. The environment Select shows only when more than one server has workflows
   on, or the named one is away or off.
3. Workflows off reads "Workflows are off" and links to Settings → Labs.
4. The run list's three tabs fill the width in equal thirds.
5. The question-kind filter appears only on "Needs you" and shows each kind's
   count.
6. A broken definition file shows the red-tinted alert strip with "Open the
   file" above everything else.
7. A run row is three lines: workflow and state, title, what it is at now and
   the relative time.
8. Skipped runs are hidden behind "Show `<n>` skipped" on the All tab.
9. Below `md` opening a run replaces the list and the feed gains a "Runs" back
   button.
10. The run feed puts waiting questions above the steps at full width.
11. The steps and "What happened" sit side by side at `@2xl`, with the right
    column sticky.
12. The side pane's tab strip scrolls sideways, each tab capped at 224px with
    its own close button.
