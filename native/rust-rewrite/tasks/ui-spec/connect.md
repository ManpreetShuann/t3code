# `connect` — authorizing `t3 connect` from the browser

Family: START. Read `_TOKENS.md`, then `pair.md` for the `StandalonePage` frame.

## Originals read

- `apps/web/src/routes/connect.tsx` (13 lines)
- `apps/web/src/components/cloud/ConnectCliAuthSurface.tsx` (105 lines)
- `apps/web/src/cloud/connectCliAuth.ts`
  (`connectCliAuthRoutesEnabled`, `buildConnectCliClerkAuthorizeUrl`,
  `connectCliSignInRedirectUrl`)
- `apps/web/src/components/clerk/authRedirect.ts`,
  `components/clerk/clerkLoadFailure.ts`

Route path: `/connect`. `beforeLoad` redirects to `/` (replace) when
`connectCliAuthRoutesEnabled()` is false, so a build without cloud CLI auth has
no such screen at all.

## What it is

A redirect waypoint, not a form. `t3 connect` in a terminal prints a URL; this
page reads the authorization request out of it, makes sure a T3 Connect account
is signed in, then sends the window on to the Clerk authorize URL. The whole
screen is a header, and sometimes one button.

## States

All four use `StandalonePage` + `StandalonePageHeader` and nothing else but the
optional button block (`div` with `mt` 24 holding a default-size `Button`).

| State | Context | Title | Description | Button |
| --- | --- | --- | --- | --- |
| no request in the URL | **"Authorization request"** | **"This connect link is incomplete"** | **"The link is missing its authorization request. Re-run `t3 connect` in your terminal and open the freshly printed URL."** | — |
| Clerk failed to load | **"Browser authorization"** | **"Connecting your terminal"** | per sign-in state, below | **"Retry sign-in"** |
| loaded, not signed in | **"Browser authorization"** | **"Connecting your terminal"** | **"Sign in to continue authorizing T3 Connect for your CLI."** | **"Sign in"** |
| signed in | **"Browser authorization"** | **"Connecting your terminal"** | **"Redirecting to authorize T3 Connect for your CLI…"** | — |

The incomplete-link description carries a literal backtick-quoted
`t3 connect` inside the sentence; it is plain text in the original, not a `code`
element, so it renders in the body face.

The redirecting description ends with the single ellipsis character `…`.

While Clerk is still loading and nobody is signed in, the header shows the
sign-in description with **no** button, because the button only appears once
`isLoaded` is true. That is a real intermediate paint and a port should match it.

## Behaviour

One effect, once Clerk has loaded and no redirect is in flight:

- not signed in → open the Clerk sign-in modal, once, guarded by a ref. Its
  redirect URL is `connectCliSignInRedirectUrl(request, window.location.href)`,
  passed through `resolveClerkSignInProps(..., isElectron)` so Electron gets the
  external-browser treatment.
- signed in → build `buildConnectCliClerkAuthorizeUrl(request)` and
  `window.location.assign` it, guarded by a redirecting ref. A null authorize
  URL leaves the page on the "Redirecting…" text with nothing happening.

"Sign in" reopens the same modal by hand; "Retry sign-in" calls `retryClerkLoad`.

No keyboard shortcuts. The only focusable thing is the single button, when there
is one.

## Data

- `readConnectAuthorizeRequest(new URL(window.location.href))` — read once into
  state, so later URL edits are ignored
- Clerk: `useAuth()` → `{isLoaded, isSignedIn}`; `useClerk().openSignIn`
- `useClerkLoadFailed()`
- No RPC tags. Everything here is Clerk plus a window navigation.

## Checklist

1. A build with CLI auth disabled never shows this screen; `/connect` lands on
   home instead.
2. A URL with no authorization request shows the incomplete-link header and no
   button.
3. The context line sits on the header's right, baseline-aligned with "Code", at
   14px muted.
4. Signed in, the page shows "Redirecting to authorize T3 Connect for your CLI…"
   with a single ellipsis character and no button, and then leaves.
5. The Clerk sign-in modal opens by itself exactly once, never twice on a
   re-render.
6. "Sign in" and "Retry sign-in" never both show.
7. An authorize URL that cannot be built leaves the redirecting text up rather
   than erroring.
