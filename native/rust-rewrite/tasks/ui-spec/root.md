# `root` — the root route shell

Family: SHELL. Read `_TOKENS.md` first.

## Originals read

- `apps/web/src/routes/__root.tsx` (427 lines)
- `apps/web/src/components/AppSidebarLayout.tsx`
- `apps/web/src/branding.ts` (`APP_DISPLAY_NAME`)

Route path: none. `__root.tsx` is TanStack Router's root; it wraps every other
route and owns no URL of its own.

## What it draws

Nothing visible of its own in the normal case. It is three things: a provider
stack, a branch table that decides which shell a path gets, and two
full-page fallbacks (not found, router error).

### Provider stack, outermost first

```
ToastProvider                      — survives a root branch switch, so a toast
  AnchoredToastProvider              raised during /welcome -> app shell is not lost
    SharedTooltipProvider          — one tooltip instance for every trigger in the app
      RootRouteBranch
```

A GPUI port needs the same lifetime rule: the toast host and the single tooltip
host must outlive a shell swap.

### Branch table (`RootRouteBranch`, `__root.tsx:158-250`)

Evaluated in this order; the first match wins.

| Condition | Renders |
| --- | --- |
| `pathname == GUEST_PAGE_PATH` | bare `<Outlet/>` — no shell, no sidebar |
| `pathname` in `/pair`, `/connect`, `/connect-agent`, `/approve-agent` | bare `<Outlet/>` |
| a hosted prompt-link landing is pending | that landing |
| auth gate is neither `authenticated` nor `hosted-static` | bare `<Outlet/>` |
| `pathname == /welcome` | `appHosts` + `appShell`, with `showSidebar={false}` |
| otherwise | `FirstRunGate` wrapping `appHosts`, `EventRouter`, `appShell` |

`appShell` is always `CommandPalette > AppSidebarLayout > Outlet`. The command
palette is mounted above the sidebar layout, so it is available on every app
route including `/welcome`.

`ThemeEditorHost` is mounted above both shells so a theme draft survives
navigation, `/welcome` included.

`appHosts` is 16 invisible coordinators and dialog hosts, each a modal or toast
source with no resting footprint: `DesktopAppActivationCoordinator`,
`DesktopWebLinkCoordinator`, `RunningThreadKeepAlive` (Electron only),
`RelayClientInstallDialog`, `ConnectOnboardingDialog`, `SshPasswordPromptDialog`,
`SnapShotCoordinator`, `ReopenClosedViewShortcut`, `ConfirmDialogHost`,
`WorktreeLayoutApprovalDialogHost`, `CustomSnoozeDialogHost`,
`GuestShareDialogHost`, `ThreadHandoffDialogHost`, `ThreadWorkspaceDialogHost`,
`ProjectCloneToastCoordinator`, `ConnectDeviceApprovalCoordinator`,
`AddProjectToMachineDialogHost`, `UseInAnotherAppDialogHost`, plus `DevReplayHost`
in dev builds only.

`returningFromWelcome` latches true on the first visit to `/welcome` and never
clears; it suppresses `EventRouter`'s initial bootstrap navigation so returning
from setup does not bounce the user off the page they chose.

## States

### Not found (`RootRouteNotFoundView`)

`<main>` `flex min-h-0 min-w-0 flex-1 items-center justify-center p-6` (24px
padding). Inner column `max-w-sm` (384px), `flex-col items-center gap-4` (16px),
centred text.

- `<h1>` `text-lg` (18px/28) `font-medium` `text-foreground`: **"Page not found"**
- `<p>` `text-sm` (14px/20) `text-muted-foreground`: **"This link doesn't point
  to a page in {APP_DISPLAY_NAME}. Go home to choose a project or start a
  thread."** — `APP_DISPLAY_NAME` is interpolated as a `<Var>`, so it is not
  translated.
- primary `Button` (size `default`: 36px high, 32px at `sm`) linking to `/` with
  `replace`: **"Go home"**

### Router error (`RootRouteErrorView`)

Rendered inside `StandalonePage` with a `StandalonePageHeader`.

- header title: **"Something went wrong."**
- header description: the error's message, or **"An unexpected router error
  occurred."** when none can be read
- primary `Button`: **"Try again"**
- `Button size="sm" variant="outline"`: **"Reload app"** (calls
  `window.location.reload()`)
- `CopyErrorButton` — `size="sm" variant="outline"`, label is a copy icon;
  swaps to a `CheckIcon` in `text-success` once copied
- a collapsible labelled **"Error report"** holding the report text

The report is built from the error's `stack` (falling back to `message`, then
`JSON.stringify`, then the literal `"No additional error details are
available."`) plus the router pathname. Pathname comes from the router, not
`window.location`, because the desktop build uses hash history where the window
path is always `/`.

Document head: `meta[name=title]` = `APP_DISPLAY_NAME`.

## Interactions and keyboard

None owned here. `ReopenClosedViewShortcut` (one of `appHosts`) owns
`mod+shift+t` → `view.reopenClosed`. Everything else is registered by
`AppSidebarLayout` (see `chat-layout.md`) or by the route below.

## Data

No RPC of its own. It reads:

- `Route.useRouteContext().authGateState.status` — `"authenticated"`,
  `"hosted-static"`, or anything else
- `useLocation().pathname`
- `isLocalEnvironmentDisabled()` — one synchronous IPC read, cached in state,
  because the setting only changes across a relaunch
- `isElectron`
- `useHostedPromptLinkLanding(hostedStatic)`

## Checklist

1. Toast host and tooltip host survive a `/welcome` → app shell switch (raise a
   toast during setup, finish setup, the toast is still there).
2. `/pair`, `/connect`, `/connect-agent`, `/approve-agent` and the guest path
   draw with no sidebar and no command palette shell.
3. `/welcome` draws the app shell with the sidebar hidden but the command palette
   still reachable.
4. An unauthenticated gate state draws the bare outlet, not the shell.
5. Not-found page: 384px centred column, 24px page padding, 16px gaps, title
   18px medium, body 14px muted, one primary "Go home" button.
6. Not-found body interpolates the product name without translating it.
7. Error page shows message, "Try again", "Reload app", a copy button, and an
   "Error report" disclosure.
8. Copy button flips to a success-coloured check after a copy.
9. Error report carries the router pathname, not `/`, on the desktop build.
10. Theme editor draft survives a navigation to `/welcome` and back.
