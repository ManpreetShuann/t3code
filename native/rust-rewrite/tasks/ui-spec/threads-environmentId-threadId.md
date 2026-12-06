# `threads-environmentId-threadId` and `projects-projectKey` — the two pure redirects

Family: ROUTE. Read `_TOKENS.md` first.

Two routes with no UI at all. Documented together because each is under ten
lines and a reviewer has nothing to screenshot.

## `threads-environmentId-threadId`

Original: `apps/web/src/routes/threads.$environmentId.$threadId.tsx` (9 lines).

Route path: `/threads/$environmentId/$threadId` — **outside** the `_chat`
layout, so it gets no sidebar while it resolves.

```tsx
component: function ThreadLinkRedirect() {
  const params = Route.useParams();
  return <Navigate to="/$environmentId/$threadId" params={params} search replace />;
}
```

`search` with no value forwards the whole incoming search string unchanged.
`replace` keeps it out of history.

Its comment states the purpose: *"A copied thread link. On the hosted app its
chooser shows first; this opens the thread after it."* So on the hosted build
the environment chooser renders at this path first, and the redirect fires once
a computer is picked.

No `beforeLoad`, no validation: an unparseable id is left for
`/$environmentId/$threadId` to reject.

### Checklist

1. `/threads/{env}/{thread}` lands on `/{env}/{thread}` with the search string
   intact.
2. The hop does not appear in history (Back from the thread goes where the user
   came from, not to `/threads/...`).
3. On the hosted build the computer chooser shows at this path before the
   redirect.
4. No sidebar is drawn while this path resolves — it is outside `_chat`.

## `projects-projectKey`

Original: `apps/web/src/routes/projects.$projectKey.tsx` (17 lines).

Route path: `/projects/$projectKey` — also outside `_chat`.

A `beforeLoad` that always throws, never a component:

1. auth gate is neither `authenticated` nor `hosted-static` →
   `redirect({to: "/pair", replace: true})`
2. otherwise →
   `redirect({to: "/settings/projects", search: {project: params.projectKey,
   machine: undefined}, replace: true})`

`machine: undefined` is written explicitly, so the target route's search is
fully specified rather than inheriting a stale `machine` value.

### Checklist

1. `/projects/{key}` lands on `/settings/projects?project={key}` with no
   `machine` parameter.
2. Signed out, it lands on `/pair` instead, and does not leak the project key
   into that URL.
3. Both hops use `replace`.
4. Nothing renders at `/projects/{key}` — not even a frame — because the redirect
   is thrown in `beforeLoad`.
