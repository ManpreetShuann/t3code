# `approve-agent` — approving an agent with the owner's T3 Connect session

Family: START. Read `_TOKENS.md`, `pair.md` (the `StandalonePage` frame) and
`connect-agent.md` (the consent screen itself) first.

## Originals read

- `apps/web/src/routes/approve-agent.tsx` (14 lines)
- `apps/web/src/components/auth/ApproveAgentSurface.tsx` (221 lines)
- `apps/web/src/components/auth/ConnectAgentSurface.tsx` (`McpConsent`,
  `readAuthorizationRequest`)
- `apps/web/src/state/connectMcpApproval.ts`,
  `@t3tools/client-runtime/state/connectMcpApproval`

Route path: `/approve-agent`. `beforeLoad` redirects to `/` (replace) unless
**both** `isHostedStaticApp()` and `hasCloudPublicConfig()` hold. So this screen
exists only in the hosted static web app with cloud config.

## What it is

The same consent screen as `connect-agent`, for an environment reached through
T3 Connect. The owner signs in to T3 Connect **here**, and the approval travels
over their cloud session, so no sign-in code is needed. The environment id comes
from `?environment=`; the agent's OAuth request from the rest of the query.

Differences from `connect-agent`, all deliberate:

| | `connect-agent` | `approve-agent` |
| --- | --- | --- |
| transport | the environment's own HTTP endpoints | `runConnectMcpApproval(environmentId, call)` over the cloud session |
| code field | shown (`acceptsCode`) | hidden |
| starting level | resolved (`read-only`) | **none** (`requireLevelChoice`), so Approve starts as "Choose what it may do" |
| environment name | the host only | the label from the transport, with the host in parentheses |
| footer | none | two link buttons |
| frame check | none | refuses to run inside an iframe |

## Pre-consent states

Each is a `StandalonePage` with `StandalonePageHeader`, context
**"Agent sign-in"**, and an optional 24px-top button block. They are evaluated in
this order, so an incomplete link beats a framed page, and a framed page beats
everything about sign-in.

| Condition | Title | Description | Button |
| --- | --- | --- | --- |
| no `?environment=` | **"This sign-in link is incomplete"** | **"Close this page and start the sign-in again from your agent."** | — |
| the page is framed | **"Open this page in its own window"** | **"For your safety, agent sign-ins cannot be approved inside another site."** | — |
| Clerk failed to load | **"Could not load sign-in"** | **"T3 Connect sign-in did not load. Check your connection, then try again."** | **"Retry sign-in"** |
| Clerk loading, or signed in with no relay session yet | **"Connecting to T3 Connect"** | **"One moment while your account loads."** | — (a `lg` muted `Spinner`, `mt` 24) |
| not signed in | **"Sign in to approve"** | **"Sign in to T3 Connect with the account this environment is linked to."** | **"Sign in"** |

`framed` is `window.top !== window.self`, read once into state. The comment
names the threat: another site could frame this page and steer a click onto
Approve. The framed check also suppresses the automatic sign-in modal, so a
framing site cannot make a sign-in pop up either. Port both.

The Clerk sign-in modal opens by itself once, when Clerk has loaded, nobody is
signed in, and the page is not framed, with `window.location.href` as its
redirect and `resolveClerkSignInProps(..., isElectron)` for the Electron path.

## The consent screen

Once signed in with a relay session, the page renders `McpConsent` with
`requireLevelChoice` and the connect transport. Everything in
`connect-agent.md`'s "Ready" section applies, minus the code field, plus this
footer:

```
div  mt 24, flex-wrap, gap 8
├── Button sm variant="link"  →  a href="{environmentUrl}/connect-agent?{query}"
│     "Use a sign-in code instead"        (only once the environment is known)
└── Button sm variant="link"  (type=button)
      "Use another account"
```

The first link rebuilds this page's query with `environment` removed and points
it at the environment's **own** `/connect-agent`, which is the code-based screen.
It appears only after the transport has reported the environment's URL, which
happens on the first successful call.

"Use another account" signs out of Clerk with `redirectUrl` set to this same
page, so the user lands back on the sign-in state for the same request.

The footer also renders on the invalid state, so a user whose approval failed can
still fall back to a code or another account.

## The connect transport

Each call goes through `runConnectMcpApproval(environmentId, call)` with the
owner's T3 Connect session, where `call` is `{kind: "approval", payload}` for the
load and `{kind: "decision", payload: {authorization, decision}}` for the
decision. Every answer also reports the environment's `{url, label}` back to the
page, which is how the header gets its label and the footer its link.

Answers map as:

| Result | `McpApprovalAnswer` |
| --- | --- |
| `ConnectMcpApprovalUnavailableError` | error, the error's own message |
| any other failure | error, **"Could not reach this environment. Try again."** |
| success, `answer.kind === "details"` | ok, the details |
| success, `answer.kind === "redirect"` | redirect to `answer.url` |
| success, `answer.kind === "refused"` | error, `answer.message` |

A redirect is still filtered by `agentRedirectUrl` (https, or http on loopback),
exactly as on `connect-agent`.

## Interactions and keyboard

Nothing of its own. The consent form's keyboard behaviour is
`connect-agent.md`'s. The two footer buttons are `variant="link"` at `size="sm"`,
so they read as text, not as controls competing with Approve and Deny.

## Data

- `?environment=` → `EnvironmentId`, read once
- the rest of the query → `AuthMcpAuthorizationRequest`
- `managedRelaySessionAtom` — the relay session; `null` while it loads
- Clerk: `useAuth()` → `{isLoaded, isSignedIn}`, `useClerk().openSignIn`,
  `useClerk().signOut`
- `useClerkLoadFailed()`, `retryClerkLoad()`
- `runConnectMcpApproval(environmentId, call)` →
  `{environmentUrl, environmentLabel, answer}`
- `isHostedStaticApp()`, `hasCloudPublicConfig()`

## Checklist

1. A non-hosted build never reaches this screen; `/approve-agent` lands on home.
2. `?environment=` missing shows the incomplete-link header with no button, even
   when the agent's request is otherwise valid.
3. Inside an iframe the page shows only "Open this page in its own window", and
   no sign-in modal appears.
4. The incomplete and framed states are checked before anything about Clerk, so
   neither flashes a spinner first.
5. Signed in with no relay session yet shows "Connecting to T3 Connect" with a
   large muted spinner.
6. Approve starts as "Choose what it may do", because no level is preselected
   here.
7. There is no sign-in code field anywhere on this route.
8. The header names the environment's label in medium weight with its host in
   parentheses, once the first call has reported them.
9. "Use a sign-in code instead" appears only after the environment is known, and
   its link drops `environment` from the query.
10. Both footer links render on the "This sign-in cannot continue" state too.
11. "Use another account" returns to this same URL after signing out.
12. The 700 ms arming delay and its focus re-arm behave exactly as on
    `connect-agent`.
