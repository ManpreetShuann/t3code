# `welcome` — first-run setup for one computer

Family: START. Read `_TOKENS.md` first.

## Originals read

- `apps/web/src/routes/welcome.tsx` (68 lines)
- `apps/web/src/components/onboarding/WelcomePage.tsx` (2128 lines)
- `apps/web/src/components/NoProjectsHero.tsx` (63 lines)
- `apps/web/src/components/onboarding/FirstRunGate.tsx` (223 lines)
- `apps/web/src/onboarding/welcomePage.logic.ts`, `onboarding/useProjectScans.ts`
- `apps/web/src/state/agentSessions.ts`, `packages/contracts/src/agentSessions.ts`
- `apps/web/src/branding.ts` (`MOBILE_APP_URL`)

Route path: `/welcome`. `beforeLoad` redirects to `/pair` (replace) unless the
auth gate is `authenticated` or `hosted-static`.

This route is reached three ways, and all three matter to a port:

1. `FirstRunGate` navigates here (replace) from `/` when it decides the wizard
   is owed.
2. The sidebar's "Set up agents" style shortcut, as `/welcome#agents:<envId>`.
3. Settings → Projects' import shortcut, as `/welcome#projects:<envId>`.

## Which computer it sets up

The hash after the colon is decoded as an `EnvironmentId`. `#projects:` also
sets `reviewProjects`, which opens the project list already expanded.

The id is trusted only once the environment catalog holds it (`resumeKnown`).
So:

- `waitingForCatalog` (catalog not ready, and either a hash id is present or
  there is no primary environment yet) renders **nothing at all** — no frame, no
  spinner.
- With a known hash id, that computer is set up.
- With an unknown hash id: `#projects:` falls through to `null`, every other
  hash falls back to the primary environment. An import shortcut must never
  silently switch computers, so `null` here means the hero below, not the wizard.
- `environmentId === null`, a pathname that is no longer `/welcome`, or a
  dismissed wizard → `NoProjectsHero` instead.

`WelcomePage` is keyed by `environmentId`, so switching computers remounts it.

## `NoProjectsHero` (the fallback, also the home empty state)

```
SidebarInset role=main  class="h-dvh min-h-0 overflow-hidden overscroll-y-none"
└── div  flex-1 flex-col, bg-background, overflow-x-hidden
    ├── WorkspacePageHeader electron            (Electron only, titlebar strip)
    └── Empty size="hero" class="flex-1"
        └── div  max-w-lg 512px, px 32, py 48
            └── EmptyHeader  max-w-none
                ├── EmptyTitle        "What should we work on?"      24px, 30px at sm
                ├── EmptyDescription  (see below)                    14px muted
                └── div  mt 24, justify-center, gap 8
                    ├── Button size="sm"           [+ 16px] "Add project"
                    └── Button size="sm" outline   [speech-bubble 16px] "Start without a project"
```

Description is **"Add a project to start your first thread."** when no scratch
environment is available, otherwise **"Add a project, or start without one."**
The second button is dropped in the first case.

- "Add project" calls `openCommandPalette({open: "add-project"})` — the same bus
  the palette listens on (`overlay-command-palette.md`).
- "Start without a project" calls `startScratchThread(scratchTargetEnvironmentId)`.
- Workspace focus area: `workspaceAreaProps("home", 1, "Home")`.

## `FirstRunGate` (wraps the whole app, decides whether `/welcome` opens)

Not a screen, but it owns two full-window states, so port it here.

Decision is `pending` | `wizard` | `app`, from `resolveFirstRunDecision` (or
`resolveHostedFirstRunDecision` when hosted-static). While `pending` the gate
renders `null` — the app root shows nothing, deliberately, including the event
router's own welcome navigation. A 4000 ms timer (`FIRST_RUN_DECISION_TIMEOUT_MS`)
flips `stalled`, which swaps the blank for the recovery screen.

`wizardOwnsRoute` is `pathname === "/"`. A direct link such as `/settings/...`
renders the app even when the decision is `wizard`, so setup can never lock a
user out.

### Recovery screen (both reasons)

```
main  class="flex h-dvh min-h-0 items-center justify-center bg-background px-6 text-foreground"
└── div  max-w-sm 384px, column, items-center, text-center
    ├── h1  text-lg 18px/28 font-semibold   {title}
    ├── p   mt 8, text-sm 14px, muted       {body}
    └── Button  mt 20, size="sm", outline   [RefreshIcon] {action}
```

| `reason` | Title | Body | Action | On press |
| --- | --- | --- | --- | --- |
| `settings` | **"Could not read settings"** | **"Your saved settings could not be loaded."** | **"Retry"** | `ensureClientSettingsHydrated()` |
| `connection` | **"Still connecting"** | **"T3 Code could not confirm this workspace."** | **"Reload"** | `window.location.reload()` |

The settings variant disables the button and spins `RefreshIcon` while
hydration status is `retrying`.

## `WelcomePage` frame

```
SidebarInset role=main  h-dvh min-h-0 overflow-hidden overscroll-y-none
└── div  flex-1 column, bg-background
    ├── WorkspacePageHeader electron                   (Electron only)
    └── div  min-h-0 flex-1 overflow-y-auto scrollbar-gutter-both
        └── div  mx-auto max-w-3xl 768px, px 24, pt 48 (80 at sm), pb 32
            ├── h1  text-2xl 24px/32 font-semibold tracking-tight
            │        "Welcome to T3 Code"
            ├── p   mt 6, text-sm 14px muted
            │        "Setting up {label}."   {label} in text-foreground
            ├── div mt 40, border-t 1px border/60
            │   ├── AgentsSection
            │   ├── div id="projects:{environmentId}"
            │   │   └── ProjectsSection | FindProjectsSection
            │   └── PhoneSection                       (conditional)
            └── div mt 24, flex-wrap, justify-between, gap 12
                └── the footer, below
```

`label` is the environment's label, or **"this computer"** when the catalog has
no label for it.

The `id="projects:{environmentId}"` anchor is what makes `/welcome#projects:<id>`
scroll to the project list.

### `WelcomeSection` — the band every part uses

```
section  grid gap-x 40, border-b 1px border/60, py 16
         sm: grid-cols-[96px minmax(0,1fr)]
├── h2   text-sm 14px, line-height 40px, muted     {title}
└── div  min-w-0                                   {rows}
```

Below `sm` the two columns stack. Titles are **"Agents"**, **"Projects"**,
**"Phone"**, in that order.

`RowIcon` is the shared 20px square icon column (`size-5`, centred, muted), so
names, checkboxes and step numbers line up down the whole page.

## Footer

Two states, driven by `agentReady` (`readyCount > 0`) and `isImporting`.

| | Left | Right text | Right button |
| --- | --- | --- | --- |
| no ready agent | `ghost-muted` **"Start without an agent"** | 12px muted **"Set up one agent to start."** | disabled, label below |
| a ready agent | empty `<span/>` spacer | — | enabled, label below |

Primary button label, in order of precedence:

1. importing with a selection → **"Importing…"**
2. importing with none → **"Starting…"**
3. `newCount > 0` → **"Import {n} project and start"** / **"Import {n} projects and start"**
4. a selection of already-known projects → **"Import threads and start"**
5. otherwise → **"Start"** (i18n context: *verb, finishes setup*)

"Importing…" and "Starting…" use the single-character ellipsis `…`, unlike
`new.md`'s three dots. Copy each as written.

Both buttons call the same `start()`:

- it sets `keepChoicesRef` when any scan has not loaded, so a Start before the
  list arrives keeps saved picks;
- with nothing selected it goes straight to `finishAfterImport()`;
- otherwise it stores the selected keys first (so a restart mid-import leaves
  them checked) and runs the import.

## Agents section

Rows are `AgentRow`, sorted ready → signIn → attention, then by name. Never by
vendor.

```
AgentRow (full)     min-h 40, py 4, gap 12
├── RowIcon  ProviderInstanceIcon 18px
├── div min-w-0 flex-1
│   ├── span  text-sm 14px font-medium, truncate     {agent name}
│   └── p     text-xs 12px muted, line-clamp-2       {detail}   (conditional)
└── div shrink-0   {status or action}

AgentRow (compact, inside the fold)   min-h 36, gap 12, icon 16px, no font-medium, no detail
```

Status / action by state:

| state | Right side |
| --- | --- |
| `ready` | 12px `font-medium` `text-success-foreground`, [check 14px] **"Ready"** (i18n context: *agent status*) |
| `checking` | 12px muted **"Checking…"** |
| `disabled` | `xs` `outline` **"Turn on"**, aria-label **"Turn on: {agent}"** |
| broken CLI version | `xs` `outline` **"Update"** (context: *verb, updates an agent CLI*), links to `/settings/providers?environmentId&instanceId` |
| Codex needing setup | `xs` `outline` **"Set up"**, `aria-expanded`, toggles the Codex card below |
| `install` (Codex / Claude Code) | `xs` `outline` [terminal 14px] **"Install"** |
| `signIn` (Codex / Claude Code) | `xs` `outline` [terminal 14px] **"Sign in"** |
| `signIn` (other) | `xs` `outline` **"Sign in"** → settings link |
| `attention` | `xs` `outline` **"Details"** → settings link |
| anything else | `xs` `outline` **"Set up"** → settings link |

Every terminal and settings action carries `aria-label="{action}: {agent}"`.

Detail line, when shown: **"Not installed"** for an uninstallable driver in
`install`; otherwise the provider's `unavailableReason`, then its compatibility
advisory message, then `provider.message`, then the provider summary headline.
`ready`, `checking` and compact rows show no detail.

### Checking and permission notes

While the checks run and nothing has been found:
`p` 14px muted with line-height 40px, **"Checking {label}…"**.

Notes render as 12px muted paragraphs indented 32px:

- **"This connection cannot control terminals."** — no terminal scope and some
  listed agent needs an install, sign-in or Codex setup.
- **"This connection cannot manage agents."** — no provider-manage scope and
  either the ACP registry row is allowed or some agent is off / needs Codex setup.

### The fold

A `Collapsible` whose trigger is a 40px-min row, gap 12, `rounded-md`, with a
2px inset focus ring:

```
CollapsibleTrigger
├── RowIcon  [plus 16px]
├── span text-sm   "Add more agents"  (muted)   when something was found
│                  "Set up an agent"  (foreground) when nothing was found
├── AgentLogoStack                               only while collapsed
└── ChevronDownIcon 16px muted, ml-auto, rotates 180° when open
```

It opens itself once, when the checks have finished and found nothing: a first
status can be wrong, so it waits for the checks, and a later check never closes
it again.

`AgentLogoStack` is up to 6 provider icons at 14px, `opacity-60 grayscale`,
gap 8, `aria-hidden`, plus the ACP registry icon when allowed. It renders
nothing when there is neither.

The panel holds `available` agents as compact rows in a 1-column grid, 2 columns
at `sm`, `gap-x` 32. When the ACP registry is allowed, one more 36px row follows:

```
RowIcon [ACPRegistryIcon 16px]  ·  14px muted "More agents in the ACP Registry"  ·  xs outline "Browse"
```

"Browse" opens `AddProviderInstanceDialog` with `showMoreProviders`, and is
disabled without provider-manage scope.

### Codex setup card

Rendered below the fold, `mt` 8, scrolled into view once on mount
(`scrollIntoView({block: "nearest"})`), delegating to
`CodexSetupSection presentation="onboarding"`. It stays mounted by instance id
while the provider's status changes, so a sign-in started after an install is
not lost; once closed, a later status change does not reopen it and move the
page. Choosing "Use existing CLI" also opens that CLI's install or sign-in
terminal, but only after Codex has finished checking the CLI (`cliTerminalStep`
returns `wait` until then).

### Install / sign-in terminal

An inline drawer, not a modal:

```
div  mt 16, rounded-lg 8, border 1px border/70, bg-background, overflow-hidden
├── header  border-b 1px border/60, bg-background/60, px 12, py 6
│   ├── span text-2xs 11px font-medium muted   {status line}
│   └── div gap 4
│       ├── Button xs ghost "Retry"      (only when the open failed)
│       └── Button xs ghost-muted "Close"
└── div  h 256
    └── TerminalViewport  autoFocus, visible   (only once ready)
```

Status line, in precedence order:

1. no terminal scope → **"This connection cannot control terminals."**
2. the write failed → **"Run `{command}` in this terminal."** with the command
   in an inline `code` on `bg-muted`, 4px horizontal padding
3. ready → **"Review the command, then press Enter to run it."**
4. the open failed → **"Could not open the setup terminal."**
5. otherwise → **"Preparing command..."** (three dots here)

The command is typed into the PTY but **not** run: the user presses Enter. The
terminal id is `onboarding-{driver}-{uuid}` under the fixed thread id
`onboarding-agent-setup`. Closing deletes its history. The drawer re-checks the
agent whenever the typed command exits, and again on close.

### `t3` on PATH (primary computer only)

```
div min-h 40, gap 12
├── RowIcon [terminal 16px]
├── p 14px muted
└── Button xs outline "Add to PATH"      (hidden once added)
```

Text before: **"Use `t3` from any terminal. Adds one line to {file}."**
Text after: **"Added to {file}. Open a new terminal to use `t3`."**
The whole row is absent when the desktop app reports no `pathSetup`.

## Projects: the ask, before any history is read

Agent history is read only once the user asks. The section starts as
`FindProjectsSection` and becomes `ProjectsSection` after "Find my projects", or
immediately when a stored selection exists or the route asked for a review.

`FindProjectsSection` renders nothing at all when no import-source agent
(Claude Code, Codex, Pi) is turned on.

```
div  min-h 40, flex-wrap, gap-x 12, gap-y 8, py 4
├── RowIcon [folder-search 16px]
├── span flex-1
│   ├── 14px font-medium  "Bring in your projects"
│   └── 12px muted        "T3 Code can read your {sources} session history to find
│                          the folders you worked in, and their git remotes."
└── Button sm outline "Find my projects"
label  gap 12, py 4, ps 32, text-xs
├── RowIcon [Checkbox, checked by default]
└── 12px muted "Also show my usage stats from these agents, which can read their
                sign-in to check limits"
```

`{sources}` is an `Intl.ListFormat` conjunction over the enabled import-source
agents, named **"Claude Code"**, **"Codex"**, **"Pi"** — so "Claude Code and
Codex", "Claude Code, Codex, and Pi".

Pressing "Find my projects" starts the scan immediately; the usage-access writes
go out in parallel and only for instances with no `usageAccess` decision yet.
Discovery goes ahead either way. A failed write raises a toast titled
**"Could not save usage access"** and Settings → Usage asks again later.

## Projects: the list

| state | Render |
| --- | --- |
| scan pending, no candidates | 14px muted, line-height 40: **"Looking for projects in your {sources} history…"** |
| scan failed, no candidates | `role="alert"` 40px row, 14px muted: **"Could not check projects. {error}"** + `ghost` `sm` **"Retry"** |
| no candidates, scan truncated | 12px muted `role="status"`, line-height 40: **"Scan limit reached. Some projects or conversations may be missing."** |
| no candidates, not truncated | the whole section renders nothing |
| candidates | the header row below |

```
div min-h 40, gap 12, py 4
├── label flex-1 gap 12
│   ├── RowIcon [Checkbox: checked | indeterminate | off]
│   └── span flex-1
│       ├── 14px font-medium  "Import {n} project and their threads" /
│       │                     "Import {n} projects and their threads" /
│       │                     "Import projects and their threads"  (when none selected)
│       └── 12px muted        "From your {sources} history"
└── Button ghost-muted xs, aria-expanded
    "Review all {n}"  /  "Hide"     + ChevronDownIcon 14px, rotates 180° when open
```

The master checkbox is `indeterminate` when the selection is a strict subset
*and* is not exactly the default set. Checking it selects the default set, not
everything: recent new projects if any, else all new ones, else every candidate.
Unchecking records `optedOut`.

Without import permission the master checkbox is unchecked and disabled, the
"Review all" button is absent, and Start simply skips the projects.

### The review list

```
fieldset  -mx 6, mt 4, disabled while importing
├── div  px 8, text-xs muted, justify-between
│   ├── span role=status  "{selected} of {total} selected"
│   └── div gap 4
│       ├── Button ghost xs "Select all"    disabled when all are selected
│       └── Button ghost xs "Select none"   disabled when none is selected
└── ScrollArea scrollFade  mt 4, max-h 320
    └── div  space-y 2, pr 12
        └── repository groups, then "Other folders"
```

The `-mx-1.5` pulls the list's checkboxes into line with the master checkbox
above it.

A repository group with one candidate collapses into a single row. With more, it
is a `Collapsible` that is **open by default**:

```
div  gap 10, rounded-md 6, px 8, py 6, hover:bg-muted/40
├── Checkbox   (group: checked | indeterminate | off)
└── CollapsibleTrigger flex-1 gap 6
    ├── ChevronRightIcon 14px muted, rotates 90° when open
    ├── span text-sm font-medium truncate   {repository label}
    └── ImportRowMeta
```

"Other folders" is the same shape but **closed** by default, with
`ChevronRightIcon`, a muted 14px label **"Other folders"**, and a right-aligned
12px tabular count **"{n} folder"** / **"{n} folders"**.

Candidate rows:

```
label  cursor-pointer, gap 10, rounded-md 6, px 8, py 6, hover:bg-muted/40
       pl 32 when nested
├── Checkbox
├── SharedTooltipTrigger variant="code", label = the full path
│   ├── span text-sm font-medium truncate    {group label}   (top-level only)
│   └── ProjectPathText                      font-mono; 12px alone, 11px muted under a label
└── ImportRowMeta        (sources column blank on nested rows)
```

`ProjectPathText` splits the path into parent and final segment: the parent
truncates, the name does not shrink, both on one baseline.

`ImportRowMeta` is a right-aligned grid of five fixed tracks,
`[16px 16px 16px 40px 36px]`, gap-x 4, 12px muted tabular-nums: one 16px cell
per import source in the fixed order `claudeAgent`, `codex`, `pi` (the icon at
12px with the source name as its `aria-label`, blank when that source has no
history for the row), then the thread count, then the relative last-active time,
or **"now"** (i18n context: *relative time*) when there is no suffix.

### Non-blocking project notices

Both render under the header, indented 32px, and leave the list usable:

- 12px muted `role="status"`: the scan-limit message above, when the scan
  truncated but candidates were still found.
- `role="alert"` 14px muted: **"Could not check projects again. {error}"**
  + `ghost` `sm` **"Retry"**.
- 14px `text-destructive`, `pt` 4: the import error, one of
  **"This connection cannot import projects or thread history."** or a decoded
  RPC failure.

## Phone section

Rendered only when `welcomeOffersPhone` holds: this is the primary computer, the
build has cloud public config, the connection has both relay read and relay
write scope, and the managed policy denies neither `remoteClients` nor
`connect`.

```
div min-h 40, gap 12, py 4
├── RowIcon [smartphone 16px]
├── span flex-1 14px font-medium  "Use T3 Code on your phone"
└── CollapsibleTrigger → Button ghost-muted xs
    "Set up" / "Hide"  + ChevronDownIcon 14px, rotates 180° when open
CollapsiblePanel
└── div  gap 32, pt 8, pb 12, pl 32
    ├── ol  flex-1, space-y 20
    │   ├── 1  14px "Scan with your phone to get the app."
    │   └── 2  PhoneConnectLink
    └── div shrink-0, rounded-lg 8, bg-white, p 6
        └── QRCodeSvg  124px, level M, margin 2
```

Step numbers are a 12px-wide muted tabular column, gap 12 from the content.

The QR code holds `https://t3.codes/mobile` — one code for both stores, which
redirects per phone. Its background stays **white** in every theme, since a dark
code on a dark card does not scan. Its accessible title is
**"T3 Code app for iPhone and Android"**.

### `PhoneConnectLink` states

Evaluated in this order; `{settings link}` is an `xs` `outline` button that
navigates to `/settings/access`.

| Condition | Content |
| --- | --- |
| signed in, link unknown, still pending | 14px muted **"Checking T3 Connect…"** |
| signed in, link check failed | 14px **"Could not check T3 Connect."** + **"Check T3 Connect"** |
| signed in, reachability `reachable` | [check 16px `text-success-foreground`, `mt` 2] 14px, gap 6: **"Your phone can reach this computer. Sign in to the app with the same account."** |
| signed in, shared, reachability still unknown | 14px **"T3 Connect is on for this computer. Sign in to the app with the same account."** |
| signed in, shared, not reachable | 14px **"T3 Connect is on, but the app cannot reach this computer."** + **"Check T3 Connect"** |
| signed in, not shared | 14px **"Signed in. Share this computer so the app can reach it."** + **"Set up T3 Connect"** |
| not signed in | 14px **"Sign in to T3 Connect here, then in the app with the same account."** + `xs` `outline` **"Sign in to T3 Connect"**, disabled until Clerk loads |
| not signed in, Clerk failed to load | the same line + `xs` `outline` **"Retry sign-in"** |

"Shared" means the link exists, is linked, is not revoked, belongs to the signed-in
cloud user, and its managed tunnel is not reported inactive. Signing in alone
does not share the computer, for example after "Not now". While the panel is
mounted the link state refreshes every 30 s, because the server rechecks the
tunnel on that period.

## Leaving, finishing, and toasts

A router blocker holds the page from Start until the landing, so leaving cannot
drop the import or the landing. A blocked navigation raises an `info` toast,
id `welcome-finishing`, title **"Finishing setup"**, description **"One moment."**
`enableBeforeUnload` is **false** on purpose: Electron cancels a quit silently
when unload is blocked, and a later visit resumes the import.

Finish writes onboarding completion, then calls `onDone(projectRef)`, which opens
a new thread in that project (replace) or navigates to `/` when there is none,
falling back to `/` if the thread fails to open.

| Toast | type | Title | Description |
| --- | --- | --- | --- |
| completion failed | error | **"Could not finish setup"** | **"Your settings could not be saved. Try again."** |
| partial import | warning, no timeout | **"Some history was not imported"** | one of the warnings below |
| clean import | success | **"Imported {n} thread"** / **"Imported {n} threads"** | — |
| turn-on failed | error | **"Could not turn on {agent}"** | the thrown message, when there is one |
| Codex save failed | error | **"Could not save Codex setup"** | the thrown message, when there is one |

Import warnings, by what happened:

- some imported and some skipped → **"Imported {n} threads."** then
  **"{m} threads could not be imported."**, joined with a space
- only skips → **"{m} threads could not be imported."**
- all imported but a project was not finished →
  **"Imported {n} threads. Some thread history could not be imported."**
- nothing imported → **"Could not import thread history."**

The completion-error toast is updated in place rather than stacked, so a
repeated Start leaves one toast.

## Interactions and keyboard

No shortcuts of its own. Everything is a button, a checkbox or a collapsible, so
Tab order follows the document: title, agents, fold trigger, project header,
review controls and list, phone, then the footer. The fold trigger takes a 2px
inset focus ring rather than an offset one.

The scroll container is the page body, with `scrollbar-gutter-both` so expanding
a section does not shift the content sideways.

## Data

Reads:

- `useEnvironments()` → `{environments, isReady}`; fields `environmentId`, `label`
- `usePrimaryEnvironmentId()`
- `serverEnvironment.providersValueAtom(environmentId)` → `ServerProvider[]`:
  `instanceId`, `driver`, `enabled`, `installed`, `auth.status`, `setup.canAuthenticate`,
  `compatibilityAdvisory.{status,message}`, `unavailableReason`, `message`
- `serverEnvironment.configValueAtom(environmentId)` → `ServerConfig`: `cwd`,
  `keybindings`, `environment.platform.os`, `managedPolicy`,
  `settings.providerInstances`
- `agentSessions.scan` (`agentSessionScan`, stale 30 s, idle TTL 5 min) →
  `{candidates, scannedAt, truncated?}`; candidate fields `path`, `title`,
  `projectId?`, `sources`, `threadCount`, `lastActiveAt`, `alreadyImported`,
  `git.{remoteKey,repository}`
- `useCloudLinkState(environmentId)` → `{linked, linkRevoked, cloudUserId, managedTunnelActive, reachability.status}`
- `useManagedPolicy(environmentId)`, `hasCloudPublicConfig()`
- `useDesktopCliCommand()` → `state.pathSetup.{added,file}`

Writes:

- `agentSessions.import` (`agentSessionImport`) with `{projectId, expectedWorkspaceRoot?}`
  → `{importedCount, skippedCount}`; errors
  `AgentSessionImportProjectNotFoundError`, `AgentSessionImportProjectChangedError`
- `project.create` (`projectEnvironment.create`) with the candidate's `title` and path
- `providers.persistInstance` (`usePersistEnvironmentProviderInstanceMutation`),
  `operation: "upsert"` — used by "Turn on", the usage-access checkbox, and the
  Codex mode switch
- `providers.refresh` (`serverEnvironment.refreshProviders`) on mount, after a
  turn-on, after each install command exits, and on terminal close
- `terminal.open` / `terminal.write` / `terminal.close` under thread id
  `onboarding-agent-setup`
- `completeOnboarding()` → client settings `onboardingCompletedAt`
- `localStorage`: `welcomeImportSelectionKey(environmentId)` holds the import
  selection, so a quit mid-import resumes

Scopes checked: `AuthRelayReadScope`, `AuthRelayWriteScope`,
`AuthProvidersManageScope`, `AuthTerminalOperateScope`,
`AuthOrchestrationOperateScope`.

## Checklist

1. With a `#projects:<unknown id>` hash the hero appears, not the wizard for the
   primary computer.
2. While the environment catalog is loading, the route paints nothing — no
   spinner, no frame.
3. The page body is 768px wide, centred, 24px side padding, with 48px above the
   title and 80px at `sm` and up.
4. Section bands are a 96px label column and a 40px gap, each with a 1px bottom
   border; below `sm` the label sits above its rows.
5. Agent rows line up on a 20px icon column, and the ready row's check and
   "Ready" are green at 12px.
6. The fold is open on first paint when no agent was found, closed when one was,
   and a later check never closes it.
7. Collapsed, the fold shows up to six grey 14px agent logos; expanded, the
   logos are gone and the agents are a 2-column grid at `sm`.
8. "Find my projects" is the only thing that starts a history scan; nothing is
   read before it.
9. The projects master checkbox goes indeterminate for a partial selection, and
   checking it selects the default set, not all candidates.
10. A repository group with several folders is open on first paint; "Other
    folders" is closed.
11. The meta column's five tracks stay aligned across groups, nested rows and
    the "Other folders" header, with nested rows showing no source icons.
12. The QR card stays white in dark mode, and the code is 124px inside 6px of
    padding.
13. The footer's primary button reads "Start" with nothing selected, "Import 3
    projects and start" with three new ones, and "Importing…" with the single
    ellipsis character while it runs.
14. "Start without an agent" is present only while no agent is ready, and the
    right-hand hint disappears as soon as one is.
15. Navigating away mid-import is blocked once, with the "Finishing setup"
    toast, and the import survives a reload because the selection is stored.
