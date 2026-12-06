# `draft-draftId` — the unsent-thread route

Family: ROUTE. Read `_TOKENS.md` first.

**The render tree lives in `environmentId-threadId.md`.** That doc covers both
thread routes, because both render through the `_chat` layout's
`ThreadRouteView`, and its `kind: "draft"` table is this route's screen. This
file covers only what is particular to the draft route: where its id comes from,
who sends the user here, what the store holds, and what promotion does to the
URL.

## Originals read

- `apps/web/src/routes/_chat.draft.$draftId.tsx` (6 lines)
- `apps/web/src/routes/_chat.tsx` (the layout that renders it)
- `apps/web/src/threadRoutes.ts`
- `apps/web/src/hooks/useThreadRouteTarget.ts`,
  `hooks/useShownThreadRouteTarget.ts`
- `apps/web/src/composerDraftStore.ts` (the draft-session surface only)
- callers: `components/Sidebar.tsx`, `components/CommandPalette.tsx`,
  `components/chat/ChatComposer.tsx`, `components/ReopenClosedViewShortcut.tsx`

Route path: `/draft/$draftId` (file route `/_chat/draft/$draftId`).

## The route file renders nothing

```tsx
export const Route = createFileRoute("/_chat/draft/$draftId")({
  component: () => null,
});
```

The comment states the rule: *"The _chat layout owns ChatView so draft promotion
keeps it mounted."* The layout reads `draftId` from the location's params itself
(`useParams({strict: false})`), resolves a `{kind: "draft", draftId}` target, and
renders `ThreadRouteView`. The route's own `component` is a stub so the layout's
`<Outlet/>` adds nothing beside it.

A port must not give this route a view of its own. An element survives a route
swap only while the same parent renders it, and the swap from `/draft/{id}` to
`/{env}/{thread}` has to keep one `ChatView` alive across it.

## Where a `draftId` comes from

`DraftId` is a branded string. It is never derived from the URL; the URL always
carries one the store already made. Four places navigate here:

| Caller | Occasion |
| --- | --- |
| `Sidebar.navigateToDraft` | the new-thread control and the project rows; it also clears the selection and closes the mobile sidebar first |
| `CommandPalette.moveDraftToAddedProject` | a project was just added for a waiting draft, and only when the location has not moved since the submit |
| `ChatComposer` | the composer promotes its own target to a route |
| `ReopenClosedViewShortcut` | reopening a closed draft view, as a `linkOptions` target |

So the route is always entered with a live store entry, or with a stale id whose
handling `environmentId-threadId.md` tabulates (`Navigate to="/" replace`).

## What the store holds for it

`useComposerDraftStore`, persisted to `localStorage` under
`t3code:composer-drafts:v1` at storage version **9**. A persisted blob of any
other version is discarded whole, not migrated. With no `localStorage` the store
falls back to an in-memory one, so a hostile or private context degrades rather
than throws.

The route reads five selectors:

| Selector | Use |
| --- | --- |
| `getDraftSession(draftId)` | the draft's own session; its absence is what makes the id stale |
| `getPromotedDraftRedirect(draftId)` | the server ref this draft became |
| `getDraftThreadByRef(ref)` | the reverse lookup, for the server route |
| `getDraftIdByRef(ref)` | the draft id still attached to a server thread before finalize |
| `hasDraftThreadsInEnvironment(environmentId)` | whether the environment has any draft threads, for the empty-state decision |

`DraftSessionState` fields: `threadId`, `environmentId`, `projectId`,
`logicalProjectKey`, `environmentSelection` (`auto` | `manual`),
`loadBalancedEnvironmentId`, `createdAt`, `runtimeMode`, `interactionMode`,
`branch`, `worktreePath`, `envMode`, `startFromOrigin`, `workspaceExplicit`,
`checkoutPullRequest.{url,branch}`, `worktreeRepositories`, `promotedTo`.

A draft already carries an `environmentId` and a `threadId`, which is why the
draft branch can mount a `ChatView` with both before any server thread exists.

`checkoutPullRequestUrlToLink` links the pull request only while the draft's
`branch` still equals the checkout's branch. The comment explains the
subtlety: right after a local checkout the live branch sync briefly writes the
stale pre-checkout branch back onto the draft before the fresh git status lands,
so matching at send time is correct and clearing on every branch write is not.

## Promotion

Promotion runs in the draft store, not in the route. The route only follows the
redirect the store leaves behind:

1. the store records `promotedTo` on the session and a
   `promotedDraftRedirects[draftId]` entry
2. the draft session goes away
3. `ThreadRouteView` sees `draftId` set, no session, and a redirect, so it
   renders the server `ChatView` **and** a `Navigate` to the server route, both
   in the same slot
4. the `ChatView` keeps the **draft's** id as its React key through that
   redirect, so the swap reuses the same instance

The key handoff and its exact table are in `environmentId-threadId.md`; do not
restate the rules, implement them once.

## Settings and Usage open over a draft too

`useShownThreadRouteTarget` keeps the last thread target as the background one
while an app-modal page (Settings, Usage) is open, comparing targets by key —
the scoped thread key for a server thread, the bare `draftId` for a draft. So
opening Settings from a draft and closing it again returns to the same draft,
with the same `ChatView` still mounted behind the modal.

## Find state

The `_chat` layout retains thread-find state per route on `onEnter` and `onStay`,
and clears it on `onLeave`. A draft target resolves to `threadRef: null` there,
so **a draft route retains no find state**. Only server threads do.

## Data

No RPC of its own. Everything comes from the draft store and from whatever
`ChatView` reads for the environment and project the draft names.

## Checklist

1. `/draft/{id}` renders through the `_chat` layout, and the route file itself
   contributes no element.
2. Sending a draft changes the URL to `/{environmentId}/{threadId}` without
   remounting the chat view, and the composer keeps its focus and caret.
3. An unknown `draftId` lands on home with a replace, not an error screen.
4. A draft route opened from the sidebar on mobile closes the sidebar and clears
   the row selection.
5. Opening Settings from a draft and closing it returns to that same draft.
6. Reloading the app restores the draft from `localStorage`, and a stored blob
   from an older version is dropped rather than half-read.
7. A draft carrying a checked-out pull request links it on send only while the
   draft's branch still matches, so a stale branch write does not link the wrong
   PR.
8. No find state survives leaving a draft route.
