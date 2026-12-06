# `connect-agent` — approving an agent's sign-in (MCP consent)

Family: START. Read `_TOKENS.md`, then `pair.md` for the `StandalonePage` frame.
`approve-agent.md` reuses the same consent component.

## Originals read

- `apps/web/src/routes/connect-agent.tsx` (7 lines)
- `apps/web/src/components/auth/ConnectAgentSurface.tsx` (496 lines)
- `apps/web/src/components/auth/ConnectAgentSurface.logic.ts`
- `apps/web/src/components/chat/runtimeModeConfig.tsx`
- `packages/contracts/src/auth.ts` (`AuthMcpClientAccess`, `mcpClientScopes`)
- `apps/web/src/components/ui/radio-group.tsx`, `ui/spinner.tsx`, `ui/alert.tsx`

Route path: `/connect-agent`. No `beforeLoad`, no redirect, no auth gate: the
agent's OAuth request is the whole input, read from the query string on mount.

This is a security screen. Every unusual thing in it — the arming delay, the
host line, the one-sentence warning — is there on purpose, and a port that
smooths any of them away weakens the product.

## What it is

An agent (an MCP client) asks for a session on this environment. The page loads
the request's details from the environment, shows who is asking and where the
access lands, asks what the agent may do, and sends an approve or a deny.

`ConnectAgentSurface` is `McpConsent` with `acceptsCode` on and the **primary
transport**: the environment's own `mcpOAuth.approval` / `mcpOAuth.decision`
HTTP endpoints, approved with a pasted code or with this browser's session.

## Loading

```
StandalonePage
├── StandalonePageHeader
│     context     "Agent sign-in"
│     title       "Checking the sign-in request"
│     description "One moment while this environment verifies the agent's request."
└── Spinner  mt 24, size="lg", tone="muted"
```

## Invalid

```
StandalonePage
├── StandalonePageHeader
│     context     "Agent sign-in"
│     title       "This sign-in cannot continue"
│     description {the failure's own message}
├── p  mt 16, text-sm 14px muted
│     "Close this page and start the sign-in again from your agent."
└── {footer}            (empty on this route)
```

Failure messages that can land in the description:

- the environment's own `AuthMcpApprovalError.message`
- **"Could not reach this environment. Try again."** for anything else
- **"The environment returned an address this page will not open."** when the
  load answered with a redirect the page refuses

## Ready

```
StandalonePage
├── StandalonePageHeader
│     context     "Agent sign-in"
│     title       "Connect {clientName}"
│     description (see below)
├── dl  mt 16, grid-cols-[auto minmax(0,1fr)], gap-x 16, gap-y 4, text-sm 14px
│   ├── dt muted  "App"                 (i18n context: the app requesting access)
│   ├── dd        "{clientName} · name set by the app"   the tail in muted
│   ├── dt muted  "Access goes to"
│   └── dd        font-medium, "{redirectHost}" + a normal-weight muted tail
├── p  mt 8, text-xs 12px muted
│     "Only approve a sign-in you just started."
├── form  mt 24, space-y 20
│   ├── sign-in code field          (only when acceptsCode)
│   ├── access level: a radio group, or one fixed line
│   ├── Alert variant="error"       (only with an error)
│   └── div flex-wrap gap 8
│       ├── Button type=submit   Approve, label below
│       └── Button outline       "Deny" / "Denying…"
└── {footer}
```

### Header description

With an `environmentLabel` (the `approve-agent` case):
**"This agent wants to use the threads in every project on {label} ({host})."**
The label is `font-medium text-foreground`; the host follows in parentheses.

Without one:
**"This agent wants to use the threads in every project on {host}."**
with the host `font-medium text-foreground`.

### The "Access goes to" tail

Read from `details.redirectHost`:

- a loopback host → **" on the computer that opened this page"**
- anything else → **" · whoever runs it gets this access"**

Both tails are `font-normal text-muted-foreground` beside a `font-medium` host.
The distinction is the point of the row: a non-loopback redirect means the
access leaves this machine.

### Sign-in code field (`acceptsCode` only)

```
div space-y 8
├── label text-sm font-medium, for=connect-agent-pairing-code   "Sign-in code"
├── Input id=connect-agent-pairing-code, nativeInput,
│         autoComplete="one-time-code", autoCapitalize="none",
│         autoCorrect="off", spellCheck=false,
│         placeholder "Paste a code", disabled while a decision is pending
└── p text-xs 12px muted
      "Get one from Use T3 Code in another app (MCP), Settings → Sharing & access,
       or `t3 auth pairing create` on this machine."
```

The command in that hint **is** a `code` element, unlike `connect.md`'s backticks.

### Access level

A code that already names its level replaces the picker with one line:

```
p text-sm:  muted "Access" (i18n context: access level)  +  font-medium {level label}
```

Otherwise a radio group:

```
div space-y 8
├── span id=connect-agent-access-label, text-sm font-medium  "What it may do"
├── RadioGroup aria-labelledby=connect-agent-access-label
│   └── one AccessOption per level, in this fixed order
└── p text-xs 12px muted
      "Beyond read only, it can start, message and stop threads, and none of them
       can run with more than the mode you pick."
```

`AccessOption`:

```
RadioPrimitive.Root  items-start, gap 12, rounded-lg 8, border 1px, px 12, py 10,
                     text-left, cursor-pointer, transition on bg/border/shadow,
                     focus-visible: 2px inset ring in `ring` + 1px offset on background
├── Icon  mt 2, size 16, text-primary when selected else text-muted-foreground
└── span min-w-0
    ├── span block text-sm 14px font-medium text-foreground   {label}
    └── span block text-xs 12px muted                         {detail}
```

Selected: `border-primary bg-background` with a 2px inset `primary/25` ring;
dark theme drops the border to transparent, fills `primary/10` and uses a 1px
`primary/30` ring. Unselected: `border-border bg-background`, hover
`bg-muted/50`; dark uses a transparent border on `white/3.5%`, hover `accent`.

The five levels, in `AuthMcpClientAccess` order, with their icons and details:

| Level | Label | Detail | Icon |
| --- | --- | --- | --- |
| `read-only` | **"Read only"** | **"Read projects and threads. Cannot start, message or change anything."** | eye |
| `approval-required` | **"Supervised"** (context: *permission mode, agent asks before acting*) | **"Ask before commands and file changes."** | lock |
| `auto-accept-edits` | **"Auto-accept edits"** | **"Auto-approve edits, ask before other actions."** | pen line |
| `auto` | **"Auto"** (context: *permission mode, provider approves routine actions*) | **"Supported providers approve routine actions; others still ask."** | shield check |
| `full-access` | **"Full access"** | **"Allow commands and edits without prompts."** | shield off |

The shield-off icon for full access is a deliberate choice over an open padlock,
which reads like a closed one at 16px.

A level above a managed ceiling is **disabled** and its detail is replaced by the
managed-ceiling message for the organization and its max runtime mode.
`read-only` is never disabled this way.

### Approve button label

| Condition | Label |
| --- | --- |
| a decision is in flight | **"Approving…"** |
| no level resolved yet | **"Choose what it may do"** |
| otherwise | **"Approve {level label}"** |

The level named is the pasted code's own level when there is one, otherwise the
resolved level. "Deny" becomes **"Denying…"** while in flight. Both use the
single ellipsis character.

## The arming delay

Approve stays disabled for **700 ms** (`ARM_DELAY_MS`) after the ready state
paints, and **re-arms from zero** on every `window` focus and every
`visibilitychange`. A click aimed at another window cannot land on Approve.
Port the timer and both listeners; a port that enables Approve immediately has
lost a defence, not a nicety.

Approve is enabled only when all of these hold: armed, no decision in flight, a
level is resolved, and a decision can actually be built.

## What a decision is

`resolveApprovalDecision`:

- a non-empty code → `{_tag: "pairing-code", access, code}`, where `access` is the
  code's own level when it carries one. **A typed code is always checked as a
  code**, even when the browser session could approve.
- no code → `{_tag: "browser-session", access, csrfToken}`, but only when the
  details carry a `csrfToken` and list that level in `oneClickAccess`.
- otherwise `null`, and Approve stays off.

Deny is always `{_tag: "deny"}` and needs no level.

`resolveMcpAccess` picks the level when the user has not: `auto` when a code is
typed, `read-only` otherwise, then lowered to the managed ceiling. Approving
with no code says nothing about intent, so it defaults to the least access.

## Redirects

`agentRedirectUrl` accepts **https**, and **http only on a loopback host**.
Anything else — `javascript:`, a file URL, a plain http host — is refused, and
the page reports **"The environment returned an address this page will not
open."** A refused redirect after a decision leaves the form up with that error
in the alert.

A decision that answers with an accepted redirect replaces the window location.
Anything else leaves the form and sets the error: the failure's message, the
unsafe-redirect message, or **"The sign-in could not continue."**

## Interactions and keyboard

- the form submits on Enter, and only approves when Approve is enabled
- the radio group is one tab stop, arrow keys move between levels, Space selects
- Deny is `type="button"`, so Enter never denies
- no global shortcuts

## Data

- query string → `AuthMcpAuthorizationRequest`, decoded whole; other parameters
  are ignored
- `mcpOAuth.approval` (HTTP, `PrimaryEnvironmentHttpClient`) with the
  authorization as payload → `AuthMcpApprovalDetails`: `clientName`,
  `environmentHost`, `redirectHost`, `csrfToken?`, `oneClickAccess?`,
  `runtimeModeCeiling?.{organization,maxRuntimeMode}`; or `{redirectTo}`
- `mcpOAuth.decision` (HTTP) with `{authorization, decision}` → `{redirectTo}`
  or an `AuthMcpApprovalError`
- `parseMcpApprovalCode(code)` → `{access}` when the code names a level
- `mcpClientScopes(access)` is what the server grants; the page never shows it

No WebSocket RPC tags. Both calls are HTTP on the primary environment.

## Checklist

1. Loading shows a large muted spinner 24px under the description, and nothing
   else.
2. A non-loopback redirect host reads "· whoever runs it gets this access"; a
   loopback one reads "on the computer that opened this page".
3. "Only approve a sign-in you just started." sits at 12px between the detail
   list and the form.
4. Approve is disabled for the first 700 ms, and goes disabled again for 700 ms
   each time the window regains focus or the tab becomes visible.
5. The five access levels appear in the order read-only, Supervised,
   Auto-accept edits, Auto, Full access, each with its own icon.
6. A selected level has a 2px inset primary ring in light mode and a 1px one in
   dark, with no border shift that moves the text.
7. A level over a managed ceiling is unclickable and shows the ceiling message
   in place of its own description.
8. With a level-bound code pasted, the radio group disappears and one "Access
   {level}" line takes its place.
9. Approve reads "Choose what it may do" until a level resolves, then
   "Approve Read only" or the chosen level's label.
10. Enter in the code field submits an approval; Enter never denies.
11. A `javascript:` redirect from the environment is refused with the
    "address this page will not open" message, and the window does not move.
12. The code field carries `autocomplete="one-time-code"`, so a phone can fill
    it.
