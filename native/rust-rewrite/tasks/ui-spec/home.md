# `home` — the index route

Family: ROUTE. Read `_TOKENS.md` first.

## Originals read

- `apps/web/src/routes/_chat.index.tsx` (126 lines)
- `apps/web/src/components/NoProjectsHero.tsx`
- `apps/web/src/components/HostedEmptyState.tsx`
- `apps/web/src/components/ui/empty.tsx`
- `apps/web/src/components/WorkspacePageHeader.tsx`
- `apps/web/src/components/Sidebar.logic.ts` (`sortScopedProjectsForSidebar`)
- `apps/web/src/hooks/useScratchProject.ts`

Route path: `/` (file route `/_chat/`), inside the `_chat` layout.

## What this screen is

Mostly a redirector. With any project available, home immediately starts a draft
thread in the most recently updated one and navigates to it with `replace`, so
the user never sees a home screen. The visible states are the three failures of
that: no projects, no computer, or the draft could not be started.

A GPUI port that draws a home screen with content has got this wrong: the
happy path renders `null` and leaves.

## Decision order

`ChatIndexRouteView`:

1. auth gate is `hosted-static` and environments are not ready yet → `null`
2. auth gate is `hosted-static` and there are zero environments →
   `HostedEmptyState`
3. otherwise → `IndexDraftLanding`

`IndexDraftLanding`:

1. pick `mostRecentProject` = the first of
   `sortScopedProjectsForSidebar(projects.filter(archivedAt == null), threads,
   "updated_at")`
2. if there is one: start a draft in it and return `null`, or `DraftStartError`
   if the start threw
3. if there is none: `NoProjectsHero` once `useAllEnvironmentShellsBootstrapped()`
   is true, else `null` — a pending environment cannot prove the workspace is
   empty

The draft start is guarded three ways: it is skipped if the router has already
left `/` (read at effect time through `useEffectEvent`, because this page can
stay mounted while the router navigates away), it is skipped if
`readProject(projectRef)` is null, and it runs at most once per attempt number.
`handleNewThread` resolving `null` bumps the attempt and retries; a throw sets
`failed`.

## State: `DraftStartError`

```
SidebarInset  role=main  class="h-dvh min-h-0 overflow-hidden overscroll-y-none"
│   workspaceAreaProps("home", 1, "Home")   — context: "the home screen"
├── WorkspacePageHeader electron            (Electron only)
└── Empty class="flex-1"                    gap 24, padding 24 / 48 at md
    └── EmptyHeader class="max-w-md"        448px, centred column
        ├── EmptyTitle      "Couldn’t start a new thread"
        ├── EmptyDescription "The project is still available. Try opening the draft again."
        └── div class="mt-5 flex justify-center"     20px top margin
            └── Button size="sm"            32px tall / 28px at sm, 9px padding, 6px gap
                ├── RefreshIcon size="md"
                └── "Try again"
```

The apostrophe in **"Couldn’t start a new thread"** is U+2019, not an ASCII
quote. Copy it exactly.

`EmptyHeader`'s default `max-w-sm` (384px) is overridden to `max-w-md` (448px).

"Try again" clears `failed` and bumps the attempt number, which re-runs the
start effect.

## State: `NoProjectsHero`

Also used by `welcome` once setup is dismissed, and by the thread route when the
workspace turns out empty.

```
SidebarInset  role=main  class="h-dvh min-h-0 overflow-hidden overscroll-y-none"
│   workspaceAreaProps("home", 1, "Home")
└── div class="flex min-h-0 min-w-0 flex-1 flex-col overflow-x-hidden bg-background"
    ├── WorkspacePageHeader electron        (Electron only; keeps a drag strip,
    │                                        because the window only moves where CSS opts in)
    └── Empty size="hero" class="flex-1"
        └── div class="w-full max-w-lg px-8 py-12"    512px, 32px / 48px padding
            └── EmptyHeader class="max-w-none"
                ├── EmptyTitle       "What should we work on?"      24px, 30px at sm+
                ├── EmptyDescription  (see below)                   14px muted
                └── div class="mt-6 flex justify-center gap-2"      24px top, 8px gap
                    ├── Button size="sm"                 [PlusIcon 16px] "Add project"
                    └── Button size="sm" variant="outline"  (conditional)
                        [MessageSquareDashedIcon 16px] "Start without a project"
```

Description, by whether a scratch environment exists:

- none → **"Add a project to start your first thread."**
- one → **"Add a project, or start without one."**

"Add project" calls `openCommandPalette({open: "add-project"})`.
"Start without a project" calls `startScratchThread(scratchTargetEnvironmentId)`
and only renders when `scratchEnvironmentId(primaryEnvironmentId)` is non-null.

`size="hero"` raises the title to `text-2xl` (24px/32), and `text-3xl` (30px/36)
at `sm` and up; `EmptyHeader`'s width cap is removed in favour of the 512px
wrapper.

## State: `HostedEmptyState`

The hosted app's home before any computer is added. No `workspaceAreaProps`.

```
SidebarInset class="h-dvh min-h-0 overflow-hidden overscroll-y-none"
└── div class="flex min-h-0 min-w-0 flex-1 flex-col overflow-x-hidden bg-background"
    ├── WorkspacePageHeader electron={isElectron} class="border-b border-border"
    │   └── span class="text-sm font-medium text-foreground md:text-muted-foreground/60"
    │       {APP_DISPLAY_NAME}
    └── Empty class="flex-1"
        ├── EmptyHeader                      384px
        │   ├── EmptyTitle        see below
        │   └── EmptyDescription see below
        └── EmptyContent                     384px, gap 16, text 14px
            └── ol class="w-full space-y-4 text-left"   16px between steps
```

Title: **"This computer is off"** when `isLocalEnvironmentDisabled()`, else
**"No computer connected"**.

Description:

- local environment off → **"Turn it back on, or connect a different computer."**
- cloud enabled → **"Your agents run on your computer."**
- otherwise → **"Your agents run on your computer. Start T3 Code there first."**

Content, when the local environment is off: a single
`Button size="sm"` linking to `/settings/connections`, label **"Open
Environments"**. No steps list.

Otherwise an ordered two-step list. A step is
`li class="flex gap-3"` (12px) with a `span class="w-2 shrink-0 pt-1
text-muted-foreground"` (8px wide, 4px top padding) holding the number, and
`div class="min-w-0 flex-1"` holding the body.

### Cloud steps (`T3ConnectSteps`, when `hasCloudPublicConfig()`)

Step 1, by auth state:

- Clerk failed to load → `Button size="sm"` **"Retry sign-in"**
- signed in → `p class="flex items-center gap-1.5 text-muted-foreground"` with a
  16px `CheckIcon` and **"Signed in"**
- otherwise → `Button size="sm"` **"Sign in"**, disabled until Clerk is loaded

Step 2: a `RunOnComputer` block for `t3 connect`, then, only when signed in, a
`div class="mt-4 space-y-1.5"` (16px top, 6px between rows) holding
`CloudEnvironmentConnectRows` with `refreshWhileEmpty`. Its empty slot is
`p class="text-xs text-muted-foreground"` reading **"Waiting for your
computer…"** (U+2026 ellipsis).

Discovered computers are auto-selected only once `discoverySettled` — every
discovered row has `availability !== "checking"` — because adding the first
computer unmounts this screen, and every compatible registration must be queued
before that.

### Pairing steps (`PairingSteps`, no cloud config)

Step 1: `RunOnComputer` for `t3 pair`.
Step 2: `Button size="sm"` linking to `/settings/connections`, label
**"Add pairing link"**.

### `RunOnComputer`

- `p`: **"Run on your computer:"**
- `InstallT3Commands command={command} class="mt-2"` — the copyable command block
- an anchor `class="mt-2 inline-block text-xs text-muted-foreground underline
  underline-offset-2 hover:text-foreground"`, `target="_blank"`
  `rel="noreferrer noopener"`, href `DESKTOP_DOWNLOAD_URL`, label **"Or download
  the desktop app"**

## Interactions

No keyboard shortcuts of its own. The buttons are the only controls. `mod+k`
reaches the command palette as everywhere else.

## Data

No direct RPC. Reads:

- `Route.useRouteContext().authGateState`
- `useEnvironments()` → `{environments, isReady}`
- `useProjects()` — fields read: `archivedAt`, `environmentId`, `id`
- `useVisibleThreadShells()` — feeds the `updated_at` sort
- `useAllEnvironmentShellsBootstrapped()`
- `readProject(projectRef)`
- `useNewThreadHandler()` → `handleNewThread(projectRef, {replace: true})`,
  which dispatches `orchestration.launchThread`
- `usePrimaryEnvironmentId()`, `useScratchProject()`
- `useRelayEnvironmentDiscovery()` (hosted only) — field read: `availability`
- `useAuth()` from Clerk (hosted cloud only) → `{isLoaded, isSignedIn}`,
  `treatPendingAsSignedOut: false`
- `isLocalEnvironmentDisabled()`, `hasCloudPublicConfig()`, `isElectron`
- `branding`: `APP_DISPLAY_NAME`, `DESKTOP_DOWNLOAD_URL`

## Checklist

1. With one or more projects, `/` renders nothing and lands on a draft thread in
   the most recently updated project.
2. The redirect uses `replace`, so Back does not come straight back to `/`.
3. Leaving `/` while the start is in flight does not navigate the user back.
4. `NoProjectsHero`: 512px column, 32px horizontal and 48px vertical padding,
   title 24px (30px at `sm`+), 24px above the buttons, 8px between them.
5. "Start without a project" is absent when no scratch environment exists, and
   the description changes to match.
6. With no projects and environments still bootstrapping, nothing is drawn — no
   flash of "What should we work on?".
7. `DraftStartError`: 448px header, 20px above a single `sm` primary button, the
   curly apostrophe in "Couldn’t".
8. Hosted with no computers: header carries a 1px bottom border and the product
   name at 14px medium (muted at `md`+), and a numbered two-step list with 16px
   between steps and a 8px-wide number gutter.
9. Hosted step 1 has three faces: "Sign in", a muted "Signed in" with a check,
   and "Retry sign-in".
10. With the local environment off, the hosted screen shows "This computer is
    off" and a single "Open Environments" button, no steps.
11. On Electron every one of the three states keeps a `WorkspacePageHeader` strip
    so the window stays draggable.
12. Each state fills the viewport exactly (`h-dvh`, no scroll, no overscroll
    bounce).
