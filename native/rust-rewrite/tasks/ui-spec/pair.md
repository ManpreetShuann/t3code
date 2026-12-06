# `pair` — pairing this browser with a backend

Family: START. Read `_TOKENS.md` first. This file also defines the
`StandalonePage` frame that `connect.md`, `connect-agent.md` and
`approve-agent.md` reference.

## Originals read

- `apps/web/src/routes/pair.tsx` (61 lines)
- `apps/web/src/components/auth/PairingRouteSurface.tsx` (348 lines)
- `apps/web/src/components/ui/standalone-page.tsx`
- `apps/web/src/components/ui/alert.tsx`, `components/ui/input.tsx`
- `apps/web/src/index.css` (`@utility dialog-glass`, glass custom properties)

Route path: `/pair`.

`beforeLoad` passes `authGateState` into the route context and redirects to `/`
(replace) when the gate is already `authenticated`, `hosted-static` or `guest`.
A `hosted-pairing` gate returns the state and renders the hosted surface. The
route has a `pendingComponent`, so the loading state is a real screen.

Three surfaces live here:

| Surface | When |
| --- | --- |
| `PairingPendingSurface` | the route is pending |
| `HostedPairingRouteSurface` | gate status `hosted-pairing` |
| `PairingRouteSurface` | every other unauthenticated gate |

`authGateState` missing entirely renders `null`.

## The shared frame: `StandalonePage`

Used by every screen in the START family except `welcome` and `guest`.

```
div  h-full, items-center-safe, justify-center, overflow-y-auto
     scrollbar-gutter-both, bg-background, text-foreground
     px 16 (24 at sm), py 40
└── section  .dialog-glass, w-full, max-w-xl 576px, rounded-2xl 16px, border 1px, p 24
    └── {children}
```

`items-center-safe` keeps an oversized card top-aligned instead of clipping its
head. The page owns scrolling, because the app root cannot scroll.

`.dialog-glass` (`index.css:460`) is:

- background `color-mix(in srgb, var(--background) 80%, transparent)`
  (`--glass-opacity` 80%)
- `backdrop-filter: blur(12px) saturate(1.14)` — dark theme uses 16px blur and
  1.08 saturation (`index.css:159`)
- border `color-mix(in srgb, var(--contrast-foreground) 10%, transparent)`;
  dark: `white 8%`
- shadow `0 24px 64px -24px rgb(0 0 0 / 65%)`; dark adds an
  `inset 0 1px rgb(255 255 255 / 4%)` highlight over `0 24px 72px -20px rgb(0 0 0 / 90%)`
- where `backdrop-filter` is unsupported the background falls back to the opaque
  `--popover`

A GPUI port with no backdrop blur should take that fallback: opaque `--popover`
with the same border and shadow.

### `StandalonePageHeader`

```
div  items-baseline, justify-between, gap 12, text-muted-foreground
├── span role=img aria-label="T3 Code"   items-baseline, gap 6
│   ├── T3Wordmark   h 12px, width auto, text-foreground
│   └── span         text-lg 18px/28, font-medium, tracking-tight   "Code"
└── span text-sm 14px   {context}      (omitted when absent)
h1  mt 24, text-xl 20px/28, leading-tight, font-semibold   {title}
p   mt 8,  text-sm 14px, text-muted-foreground             {description}
```

The wordmark plus the literal word **"Code"** is the product mark and is never
translated. The whole mark is one `role="img"` labelled **"T3 Code"**.

## `PairingPendingSurface`

Header only, no body, no controls:

- title **"Pairing with this environment"**
- description **"Validating the pairing link and preparing your session."**

## `PairingRouteSurface`

```
StandalonePage
├── StandalonePageHeader
│     title       "Pair with this environment"
│     description {gate description}
├── form  mt 24, space-y 16
│   ├── div space-y 8
│   │   ├── label  text-sm font-medium, for=pairing-token   "Pairing token"
│   │   └── Input  id=pairing-token, nativeInput
│   ├── Alert variant="error"   (only with an error)
│   └── div flex-wrap gap 8
│       ├── Button sm type=submit   "Continue" / "Pairing..."
│       └── Button sm outline       "Reload app"
└── div  mt 24, rounded-lg 8, border 1px border/70, bg-background/55,
        px 12, py 12, text-xs 12px, leading-relaxed, muted
    └── {supported-methods note}
```

Input: `autoCapitalize="none"`, `autoComplete="off"`, `autoCorrect="off"`,
`spellCheck=false`, disabled while submitting, placeholder
**"Paste a one-time token or pairing secret"**. Default `Input` metrics are
34px high dropping to 30px at `sm`, `rounded-lg` 8px, 1px `border-input`,
`shadow-xs/5`, 16px text dropping to 14px at `sm`, a 3px inset focus ring in
`ring` and a `placeholder:text-placeholder` colour.

The error `Alert variant="error"` is `rounded-xl` 12px, `px` 14, `py` 12,
14px text, `border-error/32` on `bg-error-surface` with `text-error-foreground`
and its description at `text-error-foreground/80`.

### Descriptions, by bootstrap method

`auth.bootstrapMethods` decides both texts.

| Methods | Header description |
| --- | --- |
| includes `desktop-bootstrap` | **"This environment expects a trusted pairing credential before the app can connect."** |
| otherwise | **"Enter a pairing token to start a session with this environment."** |

| Methods | Footer note |
| --- | --- |
| both `desktop-bootstrap` and `one-time-token` | **"Desktop-managed pairing and one-time pairing tokens are both accepted for this environment."** |
| `desktop-bootstrap` only | **"This environment is desktop-managed. Open it from the desktop app or paste a bootstrap credential if one was issued explicitly."** |
| otherwise | **"This environment accepts one-time pairing tokens. Pairing links can open this page directly, or you can paste the token here."** |

### Auto-pairing from the URL

A pairing token in the URL is read once into state, then **stripped from the URL**
and submitted automatically, guarded by a ref so it is attempted once. The field
is pre-filled with it, so a failed auto-submit leaves the token visible and
retryable.

On success the component calls `onAuthenticated()`, which in the route:
replaces history with `/`, flushes it, and does a **full
`window.location.reload()`**. The comment states why: the WebSocket and cached
scopes must be recreated against the new pairing cookie. A port that keeps the
connection alive here will serve stale scopes.

Errors come from `submitServerAuthCredential`, shown verbatim; an error with no
message falls back to **"Authentication failed."** The initial error message
from the gate (`initialErrorMessage`) is shown on first paint.

"Pairing..." uses three ASCII dots.

## `HostedPairingRouteSurface`

Adds a backend to a browser that has none. Nothing is sent to the link's host
until the user confirms, and the token stays in the URL until then, because the
root route picks this page from it.

Status is `confirm` | `pairing` | `paired` | `error`, starting at `confirm` when
the origin parsed and `error` when it did not.

```
StandalonePage
├── StandalonePageHeader   title per status, description = {message}
├── div  mt 20, rounded-lg 8, border 1px border/70, bg-background/55,
│         px 12, py 12, text-xs, leading-relaxed, muted      (only with a request)
│   └── "Host: {origin}"     the host in font-mono text-foreground/80
├── Alert variant="error" mt 20                              (only on error)
└── div  mt 24, flex-wrap, gap 8   {buttons}
```

| Status | Title |
| --- | --- |
| `confirm` | **"Add this backend?"** |
| `pairing` | **"Pairing backend"** |
| `paired` | **"Backend paired"** |
| `error` | **"Pairing failed"** |

Messages:

- origin parsed → **"This link adds a backend to this browser. Continue only if you trust it."**
- a request with an unparseable host → **"This pairing link has an invalid backend host."**
- no request at all → **"This pairing link is missing its backend host or token."**
- while pairing → **"Connecting to this backend."**
- paired, with a label → **"{label} is saved in this browser."**
- paired, without → **"The environment is saved in this browser."**
- the token was already submitted → **"This one-time pairing token was already submitted. Request a new pairing link."**
- a failure → **"{error} If the backend accepted this one-time token, request a new pairing link before retrying."**

The error alert's own body is fixed:
**"Verify the backend is reachable from this browser, supports CORS for hosted
clients, and is served over HTTPS when opening this page from HTTPS."**

Buttons by status:

| Status | Buttons |
| --- | --- |
| `confirm` | `sm` **"Add backend"**; `sm` `outline` **"Cancel"** |
| `pairing` | `sm`, disabled, **"Pairing..."** |
| `error` and retryable | `sm` **"Try again"** |
| `error` and not retryable | none |
| `paired` | `sm` `outline` **"Open app"** |

"Cancel" strips the token from the URL and sets `window.location.href = "/"`.
"Open app" does the same navigation without stripping. Only a failure that was
**not** accepted sets `canRetry`; a spent token clears the submitted ref back to
false before reporting, so a true transport failure can be retried while an
accepted token cannot.

The host line shows the **origin** (scheme and host) resolved through
`resolveRemotePairingTarget`, falling back to the raw `request.host` when the
URL did not parse. Showing the scheme is deliberate: the user is being asked to
trust it.

## Interactions and keyboard

Both surfaces are plain forms. Enter in the token field submits. Nothing else is
bound. Tab order is wordmark (not focusable), field, Continue, Reload app, then
the note (not focusable).

## Data

- route context `authGateState`: `status`
  (`authenticated` | `hosted-static` | `guest` | `hosted-pairing` | unauthenticated),
  `auth.bootstrapMethods`, `errorMessage`
- `peekPairingTokenFromUrl()`, `stripPairingTokenFromUrl()`
- `submitServerAuthCredential(credential)` — HTTP, not an RPC tag; resolves or
  throws
- `readHostedPairingRequest()` → `{host, token, label?}`
- `resolveRemotePairingTarget({host, pairingCode})` → `{httpBaseUrl}`
- `connectPairing` atom command with `{host, pairingCode}`

## Checklist

1. The card is 576px wide, 16px radius, 24px padding, centred, and top-aligned
   rather than clipped when it is taller than the window.
2. Without backdrop blur the card is an opaque `--popover`, not a translucent
   one, and keeps its border and 24px-blur shadow.
3. The wordmark sits on the same baseline as "Code" with 6px between them, and
   the pair reads as one image labelled "T3 Code".
4. The title is 20px semibold with 24px above it, and the description 14px muted
   with 8px above it.
5. A `/pair?...token...` URL clears the token from the address bar and submits
   once, leaving the token in the field if it fails.
6. A successful pairing reloads the window rather than navigating in place.
7. The footer note changes with the bootstrap methods, and all three variants
   are reachable.
8. "Pairing..." uses three dots and the button is disabled while it shows.
9. The hosted surface sends nothing before "Add backend" is pressed, and the
   token stays in the URL until then.
10. The hosted host line shows the scheme as well as the host, in a monospace
    face at 12px.
11. A spent hosted token shows "Try again" nowhere; a transport failure does.
12. "Cancel" strips the token before leaving, so the link cannot be replayed from
    history.
