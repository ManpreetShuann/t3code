# `new` — the new-thread link landing

Family: ROUTE. Read `_TOKENS.md` first.

## Originals read

- `apps/web/src/routes/_chat.new.tsx` (32 lines)
- `apps/web/src/components/promptLinks/NewThreadLinkView.tsx` (466 lines)
- `packages/shared/src/promptLinksCopy.ts` (`parseNewThreadLink`)
- `apps/web/src/components/ui/empty.tsx`

Route path: `/new` (file route `/_chat/new`).

## What it is

The landing for an external "start a thread in T3 Code" link. It parses the raw
query string, decides what to launch, launches it, and navigates away. Every
visible state is a stop on the way: the launch running, the launch refusing, or
a question only the user can answer.

The query string is read **raw** through `useLocation({select: l =>
l.searchStr})`, not through the router's parsed search, because the router's own
parsing turns `prompt=123` into a number.

The parsed link is handed to `NewThreadLinkView` with `key={search}`, so a new
link remounts the whole flow rather than resuming the previous one's state.

## Parse failure (in the route file itself)

```
SidebarInset class="h-dvh min-h-0 overflow-hidden overscroll-y-none"
└── Empty class="flex-1"
    └── EmptyHeader class="max-w-md"           448px
        ├── EmptyTitle        "Could not open the link"
        └── EmptyDescription  {parsed.error}
```

`parsed.error` comes from `parseNewThreadLink(search, resolve)`, resolved through
`useMessages()` so it is already in the user's language.

Note this failure state has no `WorkspacePageHeader`, unlike every state below.

## The shared frame (`LinkPage`)

Every state inside `NewThreadLinkView` uses it:

```
SidebarInset class="h-dvh min-h-0 overflow-hidden overscroll-y-none"
├── WorkspacePageHeader electron           (Electron only)
└── Empty class="flex-1"                   gap 24, padding 24 / 48 at md
    └── EmptyHeader class="max-w-md"       448px centred
        ├── EmptyTitle        {title}
        ├── EmptyDescription  {description}    (omitted when absent)
        └── div class="mt-5 flex justify-center gap-2"   20px top, 8px gap
            {buttons}                          (omitted when absent)
```

## States

| `state.status` | Title | Description | Buttons |
| --- | --- | --- | --- |
| `opening` | **"Opening the link..."** | — | — |
| `opened` | **"This link is open"** | — | `sm` `outline`: **"Open it again"** |
| `failed` | `state.title` or **"Could not open the link"** | `state.message` | — |
| `missing-repository` | **"You don't have {owner}/{name}"** | **"Clone it to work on it here, or start without a project."** | `sm`: **"Clone {owner}/{name}"**; `sm` `outline`: **"Use without project"** |
| `pull-request-checkout` | **"Check out {owner}/{name}#{number}?"** | **"This puts the pull request's code in a new worktree and runs your project's setup script on it."** | `sm`: **"Check out"**, or **"Checking out..."** while a handoff is live, disabled then |

"Opening the link..." and "Checking out..." use three ASCII dots, not an
ellipsis character. Copy them as written.

"Open it again" deletes the location key from `openedLinkKeys`, clears
`started`, and resets the status to `opening`, which re-runs the launch.

### Failure messages

These are the `state.message` values the flow sets:

- **"T3 Code could not open a new thread."**
- **"None of your machines can start a thread without a project right now."**
- **"This machine cannot clone from a link. Update T3 Code on it, or clone the
  repository from the command palette."**
- **"The clone started, but its project did not appear."**

### Model fallback notices

Shown when the link asked for something this install does not have:

- provider missing: **"The link asked for {provider}, which is not set up here,
  so your default model is used."**
- model missing from an available provider: **"The link asked for {model}, which
  {provider} does not offer here, so its default model is used."**

### Clone toasts

- failure: title **"Clone failed"**, description the thrown message or
  **"An error occurred."**
- started: title **"Cloning {owner}/{name}"**, message **"Open this link again
  when the clone finishes."**

## Why the PR checkout asks

The comment states the rule: *"Checkout runs setup from PR code, so links alone
must not start it."* A pull-request link therefore always stops at a question,
even when everything needed is present. A GPUI port must keep that gate; it is a
safety boundary, not a loading state.

The hidden-characters warning (`warnAboutHiddenCharacters(link.prompt)`) fires
once per linked prompt, through a ref, so re-renders do not re-warn.

## Interactions

Buttons only; no keyboard shortcuts of its own. The launch effect runs each
decision exactly once, guarded by `launchedRef.current === launch`.

`openedLinkKeys` is a module-level set keyed by the router location key, so going
back to an already-opened link shows **"This link is open"** rather than
launching a second thread.

## Data

- `parseNewThreadLink(searchStr, messageResolver)` → `{ok, value | error}`
- `useNewThreadHandler()` → `orchestration.launchThread`
- `usePullRequestHandoffs({environmentId, detail: {projectId, workspaceRoot,
  url}})` → `{handoff, startHandoff}`; `startHandoff("prompt-link", {prompt})`
- clone: the project-clone path, reported through `ProjectCloneToastCoordinator`
- `EnvironmentProject` fields read: `environmentId`, `id`, `workspaceRoot`
- `NewThreadLink` fields read: `kind` (`"pull-request"` among others),
  `provider`, `model`, `prompt` (`{text}`), `pullRequest` (`{owner, name,
  number}`), `repository` (`{owner, name}`)

## Checklist

1. `prompt=123` arrives as the string `"123"`, not the number 123.
2. A different link in the query remounts the flow rather than resuming the
   previous one.
3. All five states use a 448px header with 20px above the buttons and 8px
   between them; the parse-failure state has no page header while the rest do on
   Electron.
4. "Opening the link..." and "Checking out..." use three dots, and "Waiting"-style
   ellipsis characters appear nowhere here.
5. A pull-request link always stops for confirmation, even when the project and
   worktree are both ready.
6. The "Check out" button is disabled and reads "Checking out..." while a handoff
   is live.
7. Going back to a link already opened shows "This link is open" with an "Open it
   again" button, and launches nothing until that is pressed.
8. "Open it again" actually re-launches, rather than only re-rendering.
9. A link naming an unavailable provider or model still opens, with the
   corresponding fallback notice.
10. A missing repository offers both "Clone {owner}/{name}" and "Use without
    project".
11. The hidden-characters warning appears at most once per link.
