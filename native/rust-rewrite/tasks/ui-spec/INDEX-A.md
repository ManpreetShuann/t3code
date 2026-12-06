# INDEX-A — UI specs for the START, SHELL, ROUTE, CHAT, COMPOSE, FIND and NATIVE families

Every file listed here lives in this directory. Each one states the originals it
was read from, the route path, the rendered tree with px layout and theme token
names, every visible string verbatim, the states, the interactions and
shortcuts, the RPC tags with the fields read or written, and a screenshot-review
checklist.

`_TOKENS.md` is not a screen. It holds the shared scale (spacing, radii, the
repo-local font sizes, the button and empty-state tables, the default keybindings)
and **every spec here assumes it has been read first**. Read it before any of them.

The SETTINGS, WORK and PANELS families are the other spec worker's slice and are
indexed in `INDEX-B.md`.

Size is the port estimate for a GPUI implementer, not the length of the spec:

- **S** — one surface, few states, little or no live data.
- **M** — several states or a popup with its own keyboard model.
- **L** — a large stateful surface: virtualization, measurement, streaming, or a
  tree with dozens of distinct rows.

## SHELL

| Screen id | Spec | Primary originals | Size |
| --- | --- | --- | --- |
| `root` | `root.md` | `routes/__root.tsx`, `components/AppSidebarLayout.tsx`, `branding.ts` | M |
| `chat-layout` | `chat-layout.md` | `routes/_chat.tsx`, `components/AppSidebarLayout.tsx`, `components/ui/sidebar.tsx`, `components/threadSidebarWidth.ts` | M |
| `panel-sidebar` | `panel-sidebar.md` | `components/Sidebar.tsx` (3957), `Sidebar.logic.ts`, `components/sidebar/SidebarThreadHeader.tsx`, `components/sidebar/SidebarThreadRow.tsx` (2371) | L |

## ROUTE

| Screen id | Spec | Primary originals | Size |
| --- | --- | --- | --- |
| `home` | `home.md` | `routes/_chat.index.tsx`, `components/NoProjectsHero.tsx`, `components/HostedEmptyState.tsx`, `components/ui/empty.tsx` | S |
| `new` | `new.md` | `routes/_chat.new.tsx`, `components/promptLinks/NewThreadLinkView.tsx` (466), `packages/shared/src/promptLinksCopy.ts` | S |
| `environmentId-threadId` | `environmentId-threadId.md` | `routes/_chat.$environmentId.$threadId.tsx`, `components/ThreadRouteView.tsx` (263), `routes/_chat.tsx` | M |
| `linked-viaEnvironmentId-linkedEnvironmentId-linkedThreadId` | `linked-viaEnvironmentId-linkedEnvironmentId-linkedThreadId.md` | `routes/_chat.linked.$viaEnvironmentId.$linkedEnvironmentId.$linkedThreadId.tsx`, `components/chat/LinkedThreadPage.tsx`, `components/chat/LinkedThreadPane.tsx` (278) | M |
| `draft-draftId` | `draft-draftId.md` | `routes/_chat.draft.$draftId.tsx`, `composerDraftStore.ts` (draft-session surface), `hooks/useThreadRouteTarget.ts` | S |
| `threads-environmentId-threadId` | `threads-environmentId-threadId.md` | `routes/threads.$environmentId.$threadId.tsx`, `routes/projects.$projectKey.tsx` | S |
| `projects-projectKey` | `projects-projectKey.md` → points at `threads-environmentId-threadId.md` | `routes/projects.$projectKey.tsx` | S |

## START

| Screen id | Spec | Primary originals | Size |
| --- | --- | --- | --- |
| `welcome` | `welcome.md` | `routes/welcome.tsx`, `components/onboarding/WelcomePage.tsx` (2128), `components/onboarding/FirstRunGate.tsx`, `onboarding/welcomePage.logic.ts`, `onboarding/useProjectScans.ts`, `state/agentSessions.ts` | L |
| `pair` | `pair.md` | `routes/pair.tsx`, `components/auth/PairingRouteSurface.tsx`, `components/ui/standalone-page.tsx`, `index.css` (`@utility dialog-glass`) | M |
| `connect` | `connect.md` | `routes/connect.tsx`, `components/cloud/ConnectCliAuthSurface.tsx` | S |
| `connect-agent` | `connect-agent.md` | `routes/connect-agent.tsx`, `components/auth/ConnectAgentSurface.tsx`, `ConnectAgentSurface.logic.ts`, `components/chat/runtimeModeConfig.tsx` | M |
| `approve-agent` | `approve-agent.md` | `routes/approve-agent.tsx`, `components/auth/ApproveAgentSurface.tsx` | S |
| `guest` | `guest.md` | `routes/guest.tsx`, `components/guest/GuestPage.tsx` (743), `GuestHtmlRender.tsx`, `guestStream.logic.ts`, `components/chat/GuestMessageAttachments.tsx`, `packages/contracts/src/guestShare.ts` | L |

## CHAT

| Screen id | Spec | Primary originals | Size |
| --- | --- | --- | --- |
| `panel-chat-view` | `panel-chat-view.md` | `components/ChatView.tsx` (4531), `ChatView.logic.ts`, `components/chat/ChatCanvas.tsx`, `components/chat/ChatBannerLane.tsx` | L |
| `panel-chat-header` | `panel-chat-header.md` | `components/chat/ChatHeader.tsx` (417), `components/WorkspaceBreadcrumb.tsx`, `components/ui/middle-truncate.tsx`, `components/ProjectFavicon.tsx` | M |
| `panel-messages-timeline` | `panel-messages-timeline.md` | `components/chat/MessagesTimeline.tsx` (1963), `MessagesTimeline.logic.ts`, `components/chat/ThreadTimeline.tsx`, `components/chat/TimelineMinimap.tsx` | L |
| `panel-chat-markdown` | `panel-chat-markdown.md` | `components/ChatMarkdown.tsx` (2273), `components/chat/MarkdownCodeBlock.tsx`, `MarkdownCodeBlock.logic.ts`, `components/chat/MarkdownTable.tsx` | L |

## COMPOSE

| Screen id | Spec | Primary originals | Size |
| --- | --- | --- | --- |
| `panel-composer` | `panel-composer.md` | `components/chat/ChatComposer.tsx` (4453), `ComposerPrimaryActions.tsx`, `ComposerControlsBar.tsx`, `ComposerSurface.tsx` | L |
| `panel-model-picker` | `panel-model-picker.md` | `components/chat/ModelPickerContent.tsx` (1264), `ModelPickerSidebar.tsx`, `ModelListRow.tsx`, `ProviderModelPicker.tsx` | M |

## FIND

| Screen id | Spec | Primary originals | Size |
| --- | --- | --- | --- |
| `overlay-command-palette` | `overlay-command-palette.md` | `components/CommandPalette.tsx` (3498), `CommandPalette.logic.ts`, `CommandPaletteContent.tsx`, `CommandPaletteResults.tsx` | L |
| `panel-thread-find` | `panel-thread-find.md` | `components/chat/ThreadFindBar.tsx`, `ThreadFindProvider.tsx`, `threadFind.ts`, `threadFindStore.ts`, `threadFindHighlights.ts`, `useThreadFindNavigation.ts` | M |

## NATIVE

| Screen id | Spec | Primary originals | Size |
| --- | --- | --- | --- |
| `panel-native-menu` | `panel-native-menu.md` | `apps/desktop/src/window/DesktopApplicationMenu.ts` (447), `electron/ElectronMenu.ts` (320), `window/DesktopWindow.ts`, `apps/web/src/components/WorkspacePageHeader.tsx` | M |
| `overlay-native-update` | `overlay-native-update.md` | `apps/desktop/src/updates/DesktopUpdates.ts` (1540), `electron/ElectronUpdater.ts` (325), `ipc/methods/updates.ts`, `packages/contracts/src/ipc.ts` | M |

## Not covered here

- `settings-keybindings` — the keybindings editor is a SETTINGS route and the
  other spec worker has already committed a spec for it. The FIND surface it
  would have left uncovered, the in-thread find bar, is specced as
  `panel-thread-find` instead. The default binding table lives in `_TOKENS.md`.
- No spec in this slice describes a GPUI widget, a crate layout or a migration
  order. These are descriptions of the original screens only.
