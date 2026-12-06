# `environmentId-threadId` (alias `thread`) — the thread route

Family: ROUTE. Read `_TOKENS.md` first. The chat surface this route mounts is
`panel-chat-view.md`; its header `panel-chat-header.md`, its timeline
`panel-messages-timeline.md`, its composer `panel-composer.md`.

## Originals read

- `apps/web/src/routes/_chat.$environmentId.$threadId.tsx` (6 lines)
- `apps/web/src/routes/_chat.draft.$draftId.tsx` (6 lines)
- `apps/web/src/routes/_chat.tsx`
- `apps/web/src/components/ThreadRouteView.tsx` (263 lines)
- `apps/web/src/threadRoutes.ts`
- `apps/web/src/components/ui/empty.tsx`, `ui/sidebar.tsx`

Route paths: `/$environmentId/$threadId` (file route
`/_chat/$environmentId/$threadId`) and `/draft/$draftId` (file route
`/_chat/draft/$draftId`). This one doc covers both, because they render through
the same component.

## The surprise

**Both route components are `() => null`.** The comment in each file says why:
*"The _chat layout owns ChatView so draft promotion keeps it mounted."* The
`_chat` layout reads the params itself, resolves a `ThreadRouteTarget`, and
renders `ThreadRouteView`. An element only survives a route swap when the same
parent renders it, so promoting a draft to a server thread — which changes the
URL from `/draft/{id}` to `/{env}/{thread}` — must not re-parent the chat view
or the whole transcript remounts.

A GPUI port must put the thread surface in the shell, not behind the route.

## Target resolution (`threadRoutes.ts`)

```
resolveThreadRouteTarget(params):
  environmentId && threadId -> {kind: "server", threadRef}
  draftId                   -> {kind: "draft", draftId}
  otherwise                 -> null
```

`isThreadRoutePathname` compares a pathname against a ref by splitting on `/`,
expecting exactly `["", env, thread]`, and `decodeURIComponent`-ing each part,
because the router keeps reserved characters encoded in `location.pathname`. A
malformed escape returns false rather than throwing.

## Render state machine (`resolveThreadRouteRenderState`)

Returns `"loading" | "ready" | "missing" | "unreachable"`, in this order:

1. a draft thread exists, **or** the server thread exists and is not deleted →
   `ready`
2. the environment is unreachable (no enabled connection, so its shell never
   goes live) → `unreachable`
3. bootstrap is not complete → `loading`
4. the server thread exists (so it is deleted), or the unlisted detail's status
   is `deleted` → `missing`
5. the unlisted detail has no projection yet → `loading` — shell membership can
   lag a new thread, so its own detail decides
6. the projection's `deletedAt` or `archivedAt` is set → `missing`, else `ready`

`bootstrapComplete` is exactly `shellStatus === "live"`
(`isThreadRouteSnapshotAuthoritative`).

## Component tree

```
SidebarInset  class="h-svh min-h-0 overflow-hidden overscroll-y-none md:h-dvh"
│             inert={background}
├── BackgroundThreadContext value={background}
│   └── HiddenThreadContext value={background}
│       └── {view}
└── {redirect}     (only when not background)
```

`h-svh` below `md`, `h-dvh` at `md` and up: on a phone the small viewport height
keeps the composer off the browser chrome.

`background` is true when a modal page (Settings, Usage, …) is open over the
thread. It makes the whole inset `inert`, suppresses the redirect, and is passed
down through both contexts so the chat view knows it is not the foreground.

## `{view}` by target and state

### `kind: "draft"`

| Condition | Renders |
| --- | --- |
| draft session exists but its thread key is hidden | `Navigate to="/" replace` — a draft whose thread is already live and hidden, mid-promotion; never mount it |
| draft session exists | `ChatView key={draftId} draftId environmentId threadId routeKind="draft" forceExpandedMobileComposer` |
| no session, a promoted redirect whose thread is hidden | `Navigate to="/" replace` |
| no session, a promoted redirect, hiding is on, and its shell row is absent | `Navigate to="/$environmentId/$threadId" params replace` — while hiding, a thread outside the live list is judged by the server route |
| no session, a promoted redirect | `ChatView key={draftId} environmentId threadId routeKind="server"` **and** a `Navigate` to the server route — same slot and key the server route renders, so the swap keeps this instance |
| nothing | `Navigate to="/" replace` |

### `kind: "server"`

| Condition | Renders |
| --- | --- |
| `renderState === "unreachable"` | `UnreachableEnvironmentState` |
| hidden by the tag filter | `Navigate to="/" replace` |
| off-shell blocked, bootstrap complete, unlisted thread loaded | `Navigate to="/" replace` |
| off-shell blocked, otherwise | nothing (before the shell bootstraps a listed visible thread can still look off-shell) |
| `ready`, or `loading` with a shell row present | `ChatView key={handoffKey?.key} environmentId threadId routeKind="server"` |
| otherwise (`loading` with no shell row, `missing`) | nothing |

`offShellBlocked` is `hidingAnywhere && unlistedThreadRef !== null` and *not* a
loaded, visible parent: cached detail can predate a tag or an archive, so while
hiding, an off-shell thread opens only as the child of a loaded, visible parent,
because lineage never changes. Anything else stays closed.

### The handoff key

Unkeyed by default, so navigating between server threads reuses one `ChatView`.
The one exception is the draft handoff: the `ChatView` that carried a draft keeps
the draft's id as its key through the redirect to its thread, and only until the
route leaves that thread, so later visits reuse the shared unkeyed instance.

```
draftId set, session gone, redirect present
    -> keep the existing key if it is this draft, else {threadKey: redirect, key: draftId}
server ref whose threadKey matches the stored handoff
    -> keep it
server ref that still has a draft id
    -> {threadKey: serverThreadKey, key: serverThreadDraftId}
otherwise
    -> null  (unkeyed)
```

"Reached from the sidebar before finalize, the thread still has its draft" — that
is the third branch.

## Missing-thread side effect

In an effect, for a `server` target with bootstrap complete and
`renderState === "missing"`:

1. `clearPendingFileDropsForThread(target.threadRef)`
2. if the environment has any threads (`environmentThreadRefs.length > 0 ||
   environmentHasDraftThreads`) and this is not a background render,
   `navigate({to: "/", replace: true})`

So a missing thread in an empty environment stays on a blank inset rather than
bouncing to home, which would itself bounce back here.

## State: `UnreachableEnvironmentState`

```
Empty class="flex-1"                       gap 24, padding 24 / 48 at md
├── EmptyHeader                            384px centred
│   ├── EmptyTitle        "Thread unavailable"
│   └── EmptyDescription  "This thread is on an environment this app is not connected to."
└── EmptyContent                           384px, gap 16, text 14px
    └── Button size="sm" render=<Link to="/settings/connections"/>
        "Open Environments"
```

## States summary

| State | What the user sees |
| --- | --- |
| loading, shell row present | the chat view, with the timeline in its own loading state |
| loading, no shell row | an empty inset at full viewport height, background colour only |
| ready | the chat view |
| missing, environment has threads | a blink of empty inset, then home |
| missing, environment empty | an empty inset, no navigation |
| unreachable | "Thread unavailable" with one button |
| hidden by tag filter | an immediate redirect to home |
| background (modal open) | whatever the above would draw, but `inert` and with no redirect |

## Open-thread family retention

`useOpenThreadFamily(threadRef, bootstrapComplete && unlistedThreadRef !== null)`
mounts the open thread's family into `threadFamilies` while the route is on it,
so an older settled thread the shell leaves out still has a shell row that every
reader can find. The mounted key sticks to the route thread, so the row the
family brings in does not release it.

## Interactions and keyboard

None owned here. Everything comes from `chat-layout.md` (shell shortcuts) or
`panel-chat-view.md` / `panel-composer.md`.

## Data

RPC tags reached through this route's own reads:

| Tag | Read for |
| --- | --- |
| `orchestration.subscribeShell` | the shell row and `shellStatus` |
| `orchestration.subscribeThread` | the thread detail for an unlisted thread, then kept open by `ChatView` |
| `orchestration.getThreadFamily` | the open thread's family retention |

Fields read: `EnvironmentThreadShell.deletedAt`; the projection's
`thread.deletedAt`, `thread.archivedAt`, and whatever `visibilityParentKey`
reads for lineage.

Stores and atoms: `useComposerDraftStore` (`getDraftSession`,
`getPromotedDraftRedirect`, `getDraftThreadByRef`, `getDraftIdByRef`,
`hasDraftThreadsInEnvironment`); `useQuietThreadShell`;
`useEnvironmentShellStatus`; `useEnvironmentThreadRefs`;
`environmentUnreachableAtom`; `useEnvironmentThread`;
`environmentThreadShells.hiddenThreadKeysAtom`; `useAnyEnvironmentHiding`;
`useSidebarPendingFileDropStore`; `threadFamilies`.

The unlisted-thread detail is read **only** while the thread is not in the shell
and has no draft. Once listed, `ChatView` keeps that stream open and its updates
must not re-render the route.

## Checklist

1. Navigating from one server thread to another reuses one chat surface: the
   scroll position and any in-flight stream are not torn down and rebuilt.
2. Promoting a draft keeps the same chat surface through the URL change from
   `/draft/{id}` to `/{env}/{thread}` — no transcript remount, no composer
   refocus.
3. After the promoted thread is left and reopened, it uses the shared unkeyed
   surface, not the draft's key.
4. A thread id that does not exist, on an environment that has other threads,
   lands on home with `replace`.
5. The same id on an environment with no threads at all stays on an empty inset.
6. A deleted thread is `missing`, not `loading`, once the shell is live.
7. A thread on an environment with no enabled connection shows "Thread
   unavailable" and one "Open Environments" button, not a loading state.
8. A thread hidden by the tag filter redirects to home immediately.
9. Opening Settings over a thread leaves the thread drawn underneath, `inert`,
   and suppresses the thread route's redirects.
10. The inset is exactly one viewport tall, `100svh` on a phone and `100dvh` at
    `md` and up, with no scroll and no overscroll bounce.
11. `/threads/{env}/{thread}` redirects to `/{env}/{thread}` keeping the search
    string (see `threads-environmentId-threadId.md`).
12. A thread id containing reserved characters resolves: the pathname comparison
    decodes each segment.
