# `guest` — the shared-thread page for someone with a link

Family: START. Read `_TOKENS.md` first, and `panel-messages-timeline.md` for the
timeline this page reuses read-only.

## Originals read

- `apps/web/src/routes/guest.tsx` (7 lines)
- `apps/web/src/components/guest/GuestPage.tsx` (743 lines)
- `apps/web/src/components/guest/GuestHtmlRender.tsx` (98 lines)
- `apps/web/src/components/guest/guestStream.logic.ts`
- `apps/web/src/components/chat/guestMessageStyle.tsx`
- `apps/web/src/components/chat/GuestMessageAttachments.tsx`
- `packages/contracts/src/guestShare.ts`

Route path: `/guest`. No `beforeLoad`, no auth gate, no sidebar, no app shell.
This page runs for someone who is not a user of this install, so it reuses only
the timeline and a few primitives.

## How the link is read, once

`takeGuestEntry()` runs once per page load into a module-level variable:

1. the invite credential is `decodeURIComponent(location.hash.slice(1)).trim()`;
   a malformed fragment is an invalid link, not a crash
2. the share id is `inviteShareId(credential)` — the part before the first `.`
   of `<shareId>.<signature>` — or else `?share=`
3. history is **replaced** with `pathname?share=<shareId>`, or the bare pathname
   when there is none

So the credential is read once and removed from history; it lives only in memory.
Opening the page never redeems it — only submitting a name does — so a reload
before that leaves the link usable. The share stays in the URL, so a reload or a
bookmark finds this browser's session for it.

A `hashchange` listener reloads the whole page when the hash becomes non-empty.
Pasting another guest link into the same tab changes only the hash, which would
otherwise leave the first invite captured.

## Access gate

```
div  h-dvh, flex-col, bg-background, text-foreground
└── one of: Notice | NameForm | GuestSession
```

`access` starts `none` with no share id, else `checking`, and is then decided by
`GET /api/guest/session?share=…`:

| Outcome | `access` |
| --- | --- |
| 200 | `session` |
| not ok, a credential is in hand | `name` |
| not ok, no credential | `none` |
| fetch threw, a credential is in hand | `name` |
| fetch threw, no credential | `session` — offline, let the stream report what it finds |

| `access` | Screen |
| --- | --- |
| `checking` | `Notice` **"Connecting..."** |
| `name` with a credential | `NameForm` |
| `session` with a share id | `GuestSession` |
| anything else | `Notice` **"This link has ended or is not valid"** / **"Ask the owner for a new link. Each link works in one browser."** |

`Notice`:

```
div  m-auto, max-w-sm 384px, flex-col, gap 4, p 24, text-center
├── p text-sm 14px font-medium   {title}
└── p text-xs 12px muted         {detail}     (omitted when absent)
```

"Connecting..." uses three ASCII dots, here and in `GuestSession`.

## `NameForm`

```
form  m-auto, w-full, max-w-xs 320px, flex-col, gap 12, p 24
├── h1    text-base 16px font-medium   "Join a shared thread"
├── label flex-col, gap 6, text-sm, for=guest-name
│   ├── "Your name"
│   └── Input id=guest-name, autoFocus, autoComplete="name", maxLength 40
├── p role=alert, text-sm, text-destructive   {error}   (conditional)
├── Button type=submit                        "Join"    (i18n context: verb, join a shared thread)
└── p text-xs 12px muted
      "The owner sees your name and approves each message before the agent gets it."
```

Join is disabled while submitting and while the trimmed name is empty. It POSTs
`/api/guest/redeem` with `{credential, name}`. On success the captured entry's
credential is cleared, so a remount opens the session rather than the form again,
and access becomes `session`. On failure the server's own message shows in the
alert.

Errors fall back to **"Something went wrong. Try again."** for a response with no
readable message, and **"Could not reach the server."** when the fetch throws.

`GUEST_NAME_MAX_LENGTH` is 40.

## `GuestSession`

Opens an `EventSource` on `/api/guest/stream?share=…` and reduces its events into
`{view, projection, awaitingRowIds, historyCursor, ended}`. The stream closes for
good only on a non-200 response, which the guest routes send for a missing,
invalid or ended session; a network drop reconnects on its own. A `readyState` of
`CLOSED` sets `rejected`.

| Condition | Screen |
| --- | --- |
| the stream said `ended`, or it was rejected after a view had arrived | `Notice` **"This link has ended"** / **"The owner stopped sharing this thread."** |
| a view but no projection yet | `Notice` **"Connecting..."** |
| a view and a projection | `GuestThread` |
| no view, not rejected | `Notice` **"Connecting..."** |
| no view, rejected | `Notice` **"This link has ended or is not valid"** / **"Ask the owner for a new link. Each link works in one browser."** |

`document.title` is set to the shared thread's title.

`awaitingRowIds` is persisted to `sessionStorage` under `t3:guest-awaiting-rows`,
capped at 50 (`AWAITING_ROWS_LIMIT`), so a reload still knows which rows the
guest was waiting on.

### Loading earlier turns

`GET /api/guest/history?share=…&cursor=…`. A load whose cursor no longer matches
the stream's cursor is treated as stale and dropped, because a page or a
reconnect snapshot may have moved the cursor on. Failures show
**"Could not load earlier turns. Try again."** or
**"Could not reach the server."**, through the timeline's own history controls
(`hasMoreHistory`, `loading`, `error`, `onLoadEarlier`).

## `GuestThread`

```
header  shrink-0, items-center, gap 12, border-b 1px border, px 16, py 10
├── h1    min-w-0 flex-1 truncate, text-sm 14px font-medium   {thread title}
└── span  shrink-0, text-xs 12px muted, tabular-nums          {expiry}
ReadOnlyThreadTimeline  threadKey = "guest-{shareId}"
├── the owner's rows, read-only
├── renderFooter: unplaced guest messages
└── children: the composer, in a .chat-content-lane px-4, shrink-0, pb 16
```

`threadKey` deliberately contains no `:`, so the timeline finds no environment
thread behind the key and stays read-only.

The composer and the timeline both sit in `.chat-content-lane`
(`margin-inline: auto; width: 100%; min-width: 0; max-width: var(--chat-content-max-width)`)
with 16px side padding, so the guest's text wraps at exactly the owner's width.

### Expiry label

`formatGuestExpiry`: **"Expired"** at or past the deadline, **"{n}h left"** from
60 minutes up, else **"{n}m left"**, floored and never below 1. It re-renders on
a minute tick and on the deadline passing, in tabular figures so the digits do
not jitter.

### Unplaced guest messages

Guest messages the owner has not placed in the timeline yet, as a footer list:

```
ol  .chat-content-lane, flex-col, gap 16, pb 16
└── li
    └── div flex-col, items-end, gap 4
        ├── GuestMessageName   "You"  (i18n context: the guest's own messages)
        │     p: me 4, text-2xs 11px, text-guest-foreground
        │     + an sr-only " (guest)" (context: marks the sender of a message as a guest)
        ├── div {BUBBLE} + status styling
        │   ├── GuestMessageAttachments
        │   └── span {message text}        (omitted when empty)
        └── p  me 4, text-2xs 11px muted   {status label}
```

`BUBBLE` is `min-w-0 max-w-[80%] flex-col gap-2 rounded-2xl 16px p-3 text-sm
whitespace-pre-wrap [overflow-wrap:anywhere]`.

| `status` | Bubble | Text colour | Label |
| --- | --- | --- | --- |
| `pending` | 1px **dashed** `guest/50` border, transparent fill | `text-message-foreground` | **"Waiting for approval"** |
| `sent` | `bg-guest-surface` | `text-message-foreground` | **"Sent"** (context: *message status*) |
| `dismissed` | 1px dashed `guest/50`, transparent | `text-muted-foreground` | **"Not sent"** |

`--guest` is `fuchsia-500`, `--guest-foreground` `fuchsia-600` (light) and
`fuchsia-300` (dark), `--guest-surface` is
`mix(guest 14%, message-surface)`. The dashed border is what tells a waiting
message from a sent one at a glance; keep it dashed.

A dismissed message's files are deleted, so its attachments render as names only
with no URL and no link.

### Attachments in a guest message

```
div flex-col, items-end, gap 8
├── div grid, w 210px, grid-cols-2, gap 8        (only with images)
│   └── per image: aspect-[4/3], rounded-lg 8, border 1px border/80,
│       bg-background/70, overflow-hidden
│       ├── button cursor-zoom-in, aria-label "Preview {name}"  → image, object-cover
│       └── or, with no URL yet: the name centred at 11px in muted/70
└── per file: flex, gap 8, py 4, text-sm, hover:underline
    ├── PierreEntryIcon for the file name
    ├── span truncate   {name}
    └── span text-xs muted   {formatted size}
```

A served file is an `<a download>`; an unserved one is a plain `div` with no
affordance.

### Media and visuals

- Images open in a **new browser tab**, not in a viewer: guests have no image
  viewer, so `openExpandedImage` opens `preview.images[preview.index].src` with
  `window.open(url, "_blank", "noopener,noreferrer")`.
- Files open the same way, at `guestAttachmentUrl(shareId, id)`.
- `hostImageUrl` maps a path to `guestMediaUrl(shareId, path)` through
  `HostImageUrlContext`, so markdown images load over the guest route.
- An agent's HTML render is a sandboxed iframe (`GuestHtmlRender`):
  `sandbox="allow-scripts allow-forms allow-popups allow-downloads"`,
  `rounded-lg` 8, 1px `border`, filling a box whose height is
  `htmlRenderFrameHeight(reference, width, contentHeight)`. The theme rides in
  the URL fragment for the first paint and is posted on later changes. The frame
  may report its height and ask to open a link, and a link is opened **only**
  while that frame is the active element and the user activation is live, so a
  page cannot open links on its own. It cannot reach the guest's session.

## `GuestComposer`

```
form  flex-col, gap 8, rounded-3xl 20px, border 1px border, bg-card,
      px 16, pt 12, pb 10, shadow-composer (dark: shadow-composer-dark)
├── ul flex-wrap gap 8, aria-label "Attached files"       (only with staged files)
│   └── li  h 56, rounded-lg 8, border 1px border/80, bg-background/70, pe 4
│       ├── an image: a 56px square thumbnail, object-cover
│       │   or a file: ps 8, text-sm, icon + name (max-w 160, truncate) + 12px muted size
│       └── Button size="icon-xs" ghost-muted, aria-label "Remove {name}"  [X]
├── textarea  rows 2, min-h 48, max-h 240, resize-none, bg-transparent,
│             text-sm, field-sizing-content, placeholder:text-placeholder
│             aria-label and placeholder both "Message" (context: message input)
│             maxLength 4000
└── div items-center gap 12
    ├── hidden file input, multiple, aria-label "Files to attach"
    ├── ComposerControl aria-label "Attach files"   [paperclip]
    ├── GuestModelLabel
    ├── p flex-1 text-xs: the error in `text-destructive` with role=alert,
    │     else muted and truncated, "The owner approves each message"
    └── button type=submit  size 32 round, bg-message-action,
          text-message-action-foreground, shadow-xs,
          hover bg-message-action-hover, 2px focus outline in `ring`,
          disabled:opacity-64 and pointer-events-none
          aria-label "Send" (context: verb, sends the message)   [arrow-up 16px]
```

`shadow-composer` is `0 1px 2px rgb(0 0 0 / 5%)`; the dark variant is
`0 14px 32px -18px rgb(0 0 0 / 75%)`.

`GuestModelLabel` is the thread's model drawn as the owner's composer draws it —
provider icon at 16px plus the trigger display name, truncated — inside a
`ComposerControl` that is `pointer-events-none`, with
`aria-label="Model: {full name}"`. There is no way to change it.

### Keyboard and input

- **Enter** sends; **Shift+Enter** adds a line; IME composition is left alone
  (`isComposing`), and a held key does not repeat-send (`event.repeat`)
- paste: image files attach; other files attach **only** when no plain text came
  along with them
- drag and drop over the form attaches, and `dragover` is only prevented when
  the drag carries files
- the same file can be picked again after being removed, because the input's
  value is cleared on change

### Sending

POSTs `multipart/form-data` to `/api/guest/messages?share=…` with `shareId`,
`text` (trimmed), and one `file` part per staged file. On success it scrolls the
timeline to the end, clears the text **only if it still matches what was sent**,
and removes exactly the files that were sent, so anything typed or attached
while the request was in flight survives.

Send is disabled while sending and while both the trimmed text and the file list
are empty.

### Attachment limits

`guestFilesProblem`, checked on every add, with the message replacing the hint
line:

- more than 4 files → **"Attach up to 4 files to a message."**
- over 10 MB in total → **"Attached files can total up to 10 MB per message."**
- a zero-byte file, or an image outside the provider's supported types →
  **"This file cannot be attached. Images must be PNG, JPEG, GIF, or WebP."**

A rejected add leaves the previous file list untouched. Removing a file clears
the error.

`GUEST_MESSAGE_MAX_LENGTH` is 4000.

## Data

HTTP only; no WebSocket RPC. Routes are under `GUEST_ROUTE_PREFIX` = `/api/guest`
with the share in `?share=`:

| Call | Method | Reads / writes |
| --- | --- | --- |
| `/api/guest/session` | GET | whether this browser already has a session for the share |
| `/api/guest/redeem` | POST | `{credential, name}` |
| `/api/guest/stream` | GET, SSE | guest stream events → `{view, projection, awaitingRowIds, historyCursor, ended}` |
| `/api/guest/history` | GET | `cursor` → `OrchestrationV2ThreadHistoryPage` |
| `/api/guest/messages` | POST | `FormData` with `shareId`, `text`, `file`* |
| `GUEST_ATTACHMENT_ROUTE` | GET | `id` → one attachment |
| `GUEST_RENDER_ROUTE` | GET | `item` → an HTML render, with a sandbox CSP |
| guest media URL | GET | a path inside the thread's media |

`GuestShareView` fields read: `shareId`, `title`, `guestName`, `expiresAt`,
`messages`, `model.{driver,name}`. `ThreadGuestMessage` fields: `id`, `status`,
`text`, `attachments`. The projection is the same
`OrchestrationV2ThreadProjection` the owner's timeline renders.

## Checklist

1. Opening the link does not redeem it: a reload before submitting a name still
   shows the name form.
2. After the first paint the address bar holds only `?share=<id>`, with no
   fragment and no signature.
3. Pasting a second guest link into the same tab reloads the page rather than
   leaving the first invite in play.
4. The name form is 320px wide, centred, with an auto-focused field capped at 40
   characters, and Join disabled until a non-blank name is typed.
5. A waiting message has a dashed fuchsia border and a transparent fill; a sent
   one has the solid `guest-surface` fill.
6. A dismissed message's text is muted and its file names carry no link.
7. "You" and the status line are 11px, right-aligned, with 4px of end margin.
8. The expiry reads "45m left", then "2h left" above an hour, then "Expired",
   in tabular figures.
9. The composer lane and the timeline wrap at the same width, with 16px of side
   padding on each.
10. Enter sends and Shift+Enter adds a line, and holding Enter does not send
    twice.
11. Pasting an image attaches it; pasting text with a file attached does not.
12. Attaching a fifth file leaves the first four in place and shows the "up to 4
    files" message where the hint line was.
13. Clicking an image opens a new browser tab rather than an in-page viewer.
14. A send that fails keeps the typed text and the staged files.
15. The send button is a 32px circle in `message-action`, fading to 64% opacity
    when disabled.
