# `linked-viaEnvironmentId-linkedEnvironmentId-linkedThreadId` — a thread on an environment this client is not on

Family: ROUTE. Read `_TOKENS.md` first.

## Originals read

- `apps/web/src/routes/_chat.linked.$viaEnvironmentId.$linkedEnvironmentId.$linkedThreadId.tsx` (40 lines)
- `apps/web/src/components/chat/LinkedThreadPage.tsx` (70 lines)
- `apps/web/src/components/chat/LinkedThreadPane.tsx` (278 lines)
- `apps/web/src/linkedThreadSurface.ts`
- `apps/web/src/components/WorkspacePageHeader.tsx`, `WorkspaceBreadcrumb.tsx`
- `apps/web/src/components/chat/ReadOnlyThreadTimeline.tsx`

Route path: `/linked/$viaEnvironmentId/$linkedEnvironmentId/$linkedThreadId`
(file route under `/_chat`).

## Why the params are named that way

The file's own comment: *"Its params are not named `environmentId` and
`threadId`: those mean a thread this client can open."* The shell's
`resolveThreadRouteTarget` keys on those two names, so reusing them here would
make the shell try to mount a `ChatView` for a thread it cannot reach.

`beforeLoad` validates all three with `Schema.is(EnvironmentId)` /
`Schema.is(ThreadId)` and throws `notFound()` otherwise.

`validateSearch` accepts exactly one flag: `connect: true` when
`search.connect === true`, else `{}`. Its comment: *"`connect` pairs this client
with the thread's environment without being asked: a moved thread is the user's
own, so it should take messages as soon as it can."*

## Redirect first

If `useEnvironment(linkedEnvironmentId)?.connection.phase === "connected"`, the
route immediately `Navigate`s to `/$environmentId/$threadId` with `replace`.
This page exists only while the client is *not* on the thread's environment.

## Component tree

```
SidebarInset class="h-dvh min-h-0 overflow-hidden overscroll-y-none"
└── LinkedThread key={surface.id} panelRef={null} surface visible autoConnect
    └── div[data-chat-canvas]
        class="flex h-full min-h-0 flex-col
               [--chat-lane-inset-end:0px] [--chat-lane-inset-start:0px]
               [--chat-timeline-gutter:0px]"
        ├── renderHeader(title)
        │   └── WorkspacePageHeader electron class="relative bg-background"
        │       └── WorkspaceBreadcrumb ariaLabel="Thread breadcrumb"
        │           └── WorkspaceBreadcrumbItem current
        │               └── h1 class="truncate"  {title}
        ├── projection === null:
        │   ├── div class="chat-composer-lane min-h-0 flex-1 overflow-y-auto py-3"
        │   │   └── div class="chat-content-lane"   (loading or error, below)
        │   └── LinkedThreadComposer
        └── projection !== null:
            └── ReadOnlyThreadTimeline threadKey="linked-{encodeURIComponent(surface.id)}"
                └── (optional warning Alert) + LinkedThreadComposer
```

`data-chat-canvas` gives the timeline the same side gutters it has in a thread's
own chat, but all three lane insets are pinned to 0px here, so the read-only
timeline sits flush.

The timeline's `threadKey` deliberately contains **no colon**, so the timeline
finds no environment thread behind the key — it must not resolve to a local
thread.

The surface's `label` is `own?.label ?? linkedLabel ?? ` **"a linked
environment"**. `useLinkedEnvironments` is passed `null` for the via id once
connected, so it stops reading.

Title: `linkedThreadTitle({title: projection?.thread.title || surface.title},
`**"Thread on {label}"**`)` — the thread's own title when it has one, else that
fallback.

## States

### Loading (no projection, no failure)

`div class="flex items-center gap-2 text-sm text-muted-foreground"` (8px gap,
14px muted) holding `Spinner size="sm"` and **"Reading from {label}…"**
(U+2026). `{label}` is a `<Var>`, so it is not translated.

### Load failed, nothing read yet

An `Alert variant="error"` with `AlertTitle` = `failure.title`,
`AlertDescription` = `failure.detail`, and the retry action.

Retry label: **"Try again"**.

### Load failed, something read before

Inside the timeline, above the composer:
`div class="chat-composer-lane shrink-0 pb-2"` > `div class="chat-content-lane"`
> `Alert variant="warning"` with the same title and detail plus **"Showing what
was read before."** appended to the description, and the retry action.

So the same failure is an **error** alert when the pane is empty and a
**warning** alert when it has content. A port that uses one variant for both
gets the colour wrong in one of the two cases.

### Populated

`ReadOnlyThreadTimeline` with `historyControls` whose error string, when
`view.history.failed`, is **"Could not load earlier turns. Try again."**
Attachments are `noAttachmentUrls`, and `onImageExpand` / `onFileOpen` are both
`ignore`: nothing in a linked thread is openable. A visual that cannot be
rendered falls back to
`p class="chat-content-lane text-xs text-muted-foreground"` reading **"Open this
thread on {label} to see this visual."**

## The read-only composer (`LinkedThreadComposer`)

`div class="chat-composer-lane flex shrink-0 flex-col gap-1 pt-1.5 pb-4 sm:pt-2
sm:pb-5"` — 4px gap; 6px top / 16px bottom padding, becoming 8px / 20px at `sm`.

Inside `div class="relative z-10"`:

- a 16px `EyeIcon` in `text-muted-foreground`, `aria-hidden`
- `span class="min-w-0 truncate font-medium text-foreground"`: **"Read-only"**
- a status line: **"On {label} via {via} · Working"** when the thread is
  working, else **"On {label} via {via}"**. The separator is U+00B7 with a space
  either side.

`via` is `useEnvironment(surface.viaEnvironmentId)?.label ?? ` **"this
environment"**.

### The connect action

A button labelled **"Connect to interact"**, whose label becomes `sr-only` in a
container narrower than 320px
(`@max-[320px]/composer-surface:sr-only` — a container query on the
`composer-surface` container, not a viewport breakpoint).

Connect outcomes, as toasts or notices:

| Outcome | Title | Description |
| --- | --- | --- |
| connected | **"Connected to {label}"** | **"This device is paired with it and can use its threads."** |
| connecting | **"Connecting to {label}…"** | — |
| unreachable | **"{label} is not reachable from this device"** | **"Join a network it is on, such as its Tailscale network, and try again. You can keep reading here."** |
| needs a code | **"{label} needs a pairing code"** | **"Create one on it, then add it to this device as an environment."**, with a button **"Enter code"** |

With `autoConnect` (the `?connect=true` search flag), the connect runs on mount
instead of waiting for the button.

## Also used as a right-panel tab

`LinkedThreadPane` wraps the same `LinkedThread` with a real `panelRef` and a
`visible` flag, keyed by its surface id. The only difference on the page is
`panelRef={null}` and the `renderHeader` callback; the panel variant renders no
header. The page's spec is therefore the panel's spec too.

## Interactions and keyboard

No shortcuts of its own. Controls: the connect button, "Enter code", "Try
again", and the timeline's own "load earlier turns".

Nothing here can send a message, expand an image or open a file: the pane is
read-only by construction, not by a disabled flag.

## Data

| Tag | Read for |
| --- | --- |
| `orchestration.getThreadProjection` (through the via environment) | the linked thread's projection and its history pages |
| peer-link pairing commands | "Connect to interact" and "Enter code" |

Fields read: `projection.thread.title`; `view.history.failed`;
`Environment.connection.phase` (`"connected"` among others);
`Environment.label`; the connect state's `label` and `prefill.label`.

Stores: `useEnvironment`, `useLinkedEnvironments(viaEnvironmentId,
environmentId)` → a map keyed by environment id, `linkedThreadSurface({...})` →
`{id, ...}`.

## Checklist

1. Once this client is connected to the thread's own environment, the route
   leaves for `/{env}/{thread}` with `replace` and never draws.
2. Header is a breadcrumb with `aria-label` "Thread breadcrumb" holding one
   current item, the title truncated in an `h1`.
3. Title falls back to "Thread on {label}", and the label falls back to "a
   linked environment".
4. Loading shows a small spinner and "Reading from {label}…" at 14px muted with
   an 8px gap.
5. A failure with nothing read is an **error** alert; the same failure with
   content already shown is a **warning** alert with "Showing what was read
   before." appended.
6. The read-only bar shows an eye icon, "Read-only", and "On {label} via {via}",
   gaining " · Working" while the thread runs.
7. Composer lane padding is 6/16px below `sm` and 8/20px at `sm` and up.
8. Under 320px of container width the connect button becomes icon-only with an
   `sr-only` label — a container query, so it fires in a narrow right panel too,
   not only on a narrow window.
9. `?connect=true` pairs on mount with no button press.
10. The four connect outcomes read exactly as tabled, including the "Enter code"
    button on the pairing-code one.
11. Images and file links in the transcript are inert, and an unrenderable visual
    says "Open this thread on {label} to see this visual."
12. Timeline lane insets and gutter are all 0 here, unlike a normal chat.
13. An invalid environment or thread id in the path gives the router's not-found
    page, not an empty pane.
