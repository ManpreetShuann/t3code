# INDEX-B — the UI-SPEC-B slice

Written specs of the original web app's screens for the SETTINGS, WORK and
PANELS families, so a porting worker can build the GPUI screen without opening
the original. Every spec in this list was read from source in
`apps/web/src/`; none of it was observed in a running app.

**Size** is the porting effort the original implies, not the length of the
spec: **S** one group of rows or one small body, **M** several sections,
pickers or a dialog, **L** a large screen — many states, menus, dialogs, or
over ~1000 lines of original source.

Read the three shared files first. Every per-screen spec references them
instead of repeating their contents.

| Spec | What it covers | Size |
| --- | --- | --- |
| [TOKENS-B.md](TOKENS-B.md) | spacing and radius scale, type sizes, theme token names, dialog chrome, the control primitives (`Button` variants and sizes, `Switch`, `Select`, `InputGroup`, `Kbd`, `Badge`, `Empty`) | shared |
| [settings.md](settings.md) | the settings modal: frame, left nav and its search, breadcrumb header, scope sentence and scope gate, `SettingsSection` / `SettingsRow` / reset-button geometry, the searchable-setting registry | shared |
| [work.md](work.md) | the workspace page shell behind `/issues`, `/pull-requests`, `/workflows`: header, breadcrumb, panel layout controls, the list-row shape, the shared filter controls, saved views, ghosts and unavailable states | shared |

## SETTINGS

Every page below is a body inside [settings.md](settings.md)'s shell. Route is
`/settings/<name>`; the route file is
`apps/web/src/routes/_chat.settings.<name>.tsx` unless noted.

| Screen id | Route | Chief original source | Size |
| --- | --- | --- | --- |
| [settings-general](settings-general.md) | `/settings/general` | `settings/SettingsPanels.tsx` 860–1242 (`GeneralSettingsPanel`), `settings/NotificationSettings.tsx` | M |
| [settings-chat](settings-chat.md) | `/settings/chat` | `settings/SettingsPanels.tsx` 1243–1626 | M |
| [settings-appearance](settings-appearance.md) | `/settings/appearance` | `settings/AppearanceSettingsPanel.tsx` (540), `settings/ThemeSettings.tsx` (1047) | L |
| [settings-diffs](settings-diffs.md) | `/settings/diffs` | `settings/SettingsPanels.tsx` 1626–1833 | S |
| [settings-threads](settings-threads.md) | `/settings/threads` | `settings/SettingsPanels.tsx` 1834–2344 | M |
| [settings-maintenance](settings-maintenance.md) | `/settings/maintenance` | `settings/SettingsPanels.tsx` 2345–2485, `settings/StorageSettings.tsx` (954) | M |
| [settings-about](settings-about.md) | `/settings/about` | `settings/SettingsPanels.tsx` 180–487 + 2486–2569, `settings/AboutVersionTitle.tsx` | S |
| [settings-access](settings-access.md) | `/settings/access` | `settings/ConnectionsSettings.tsx` (1926), access branch | L |
| [settings-connections](settings-connections.md) | `/settings/connections` | `settings/ConnectionsSettings.tsx` (1926), environments branch | L |
| [settings-browser](settings-browser.md) | `/settings/browser` (`/settings/integrations` redirects here) | `settings/IntegrationsSettings.tsx` (1724), browser-profile half | M |
| [settings-devices](settings-devices.md) | `/settings/devices` | `settings/IntegrationsSettings.tsx` 860–1092 | M |
| [settings-keybindings](settings-keybindings.md) | `/settings/keybindings` | `settings/KeybindingsSettings.tsx` (1778), `keybindingsSettings.logic.ts` | L |
| [settings-voice](settings-voice.md) | `/settings/voice` | `settings/VoiceSettingsPanel.tsx` (1926) and its six subcomponents | L |
| [settings-diagnostics](settings-diagnostics.md) | `/settings/diagnostics` | `settings/DiagnosticsSettings.tsx` (1386), `settings/ResourceTelemetryDiagnostics.tsx` (1434) | L |
| [settings-scheduled-tasks](settings-scheduled-tasks.md) | `/settings/scheduled-tasks` | `settings/ScheduledTasksSettings.tsx` (2396), both dialogs | L |
| [settings-secrets](settings-secrets.md) | `/settings/secrets` | `settings/SecretsSettings.tsx` (285), `SecretProviderDialog.tsx` | M |
| [settings-snap-shot](settings-snap-shot.md) | `/settings/snap-shot` | `settings/SnapShotSettings.tsx` (601) + its `.logic.ts` | M |
| [settings-source-control](settings-source-control.md) | `/settings/source-control` | `settings/SourceControlSettings.tsx` (658), `SourceControlWritingSettings.tsx` (648) | L |
| [settings-projects](settings-projects.md) | `/settings/projects` | `settings/ProjectsSettings.tsx` (79), `ProjectSettingsPanel.tsx` (761), `ProjectActionsSettings.tsx` (219) | L |
| [settings-project-defaults-section](settings-project-defaults-section.md) | shared section, mounted by projects and by the per-project page | `settings/ProjectDefaultsSettings.tsx` (619) + its `.logic.ts` | M |
| [settings-worktrees](settings-worktrees.md) | `/settings/worktrees` | `settings/WorktreesSettings.tsx` (81), `BranchNamingSettings.tsx`, `StorageSettings.tsx` | M |
| [settings-archived](settings-archived.md) | `/settings/archived` | `settings/ArchivedThreadsPanel.tsx` (372) | S |
| [settings-labs](settings-labs.md) | `/settings/labs` (`/settings/beta` redirects here) | `settings/LabsSettingsPanel.tsx` (453) | S |
| [settings-open-source-licenses](settings-open-source-licenses.md) | `/settings/open-source-licenses` | `settings/OpenSourceLicenses.tsx` (318) + its `.logic.ts` | S |

`/settings/providers` is **not** in this slice (Dot's lane).

## WORK

| Screen id | Route | Chief original source | Size |
| --- | --- | --- | --- |
| [issues](issues.md) | `/issues` | `issue/IssuesPage.tsx` (1006), `issue/IssueListFilterPickers.tsx` (696), `issue/IssueRow.tsx`, `issuePresentation.tsx`, `client-runtime/issueList.ts` | L |
| [pull-requests](pull-requests.md) | `/pull-requests` | `pullRequest/PullRequestsPage.tsx`, `PullRequestsColumn.tsx`, `PullRequestListFilters.tsx`, `PullRequestRow.tsx`, `PullRequestSpeedActions.tsx`, `pullRequestList.logic.ts` | L |
| [usage](usage.md) | `/usage` — a **route modal**, not a workspace page | `usage/UsagePage.tsx` (1490), `usageShortcuts.ts`, `usageProviders.ts`, `UsageShareBar.tsx`, `UsageLimits.tsx` | L |
| [workflows](workflows.md) | `/workflows` (behind a per-server Labs switch) | `workflows/WorkflowsPage.tsx` (457), `WorkflowRunsView.tsx` (661), `WorkflowPane.tsx`, `WorkflowDefinitionEditor.tsx` | L |

## PANELS

`panel-right-tabs` is the container the other four sit inside; read it first.

| Screen id | What it is | Chief original source | Size |
| --- | --- | --- | --- |
| [panel-right-tabs](panel-right-tabs.md) | the right panel frame (four modes, width, collapse, focus return) and the tab strip, context menu, surface launcher and empty state | `RightPanelTabs.tsx` (1896), `preview/PreviewPanelShell.tsx` (246), `preview/RightPanelResizeHandle.tsx`, `hooks/usePreviewPanelInlineSize.ts` | L |
| [panel-diff](panel-diff.md) | the Changes surface: scope and repository menus, the comparison refs and base-ref combobox, the nine right-hand controls, the five body gates and six bodies, the file tree | `DiffPanel.tsx`, `DiffPanelShell.tsx`, `diff/*` | L |
| [panel-files](panel-files.md) | the Files surface: explorer pane, browser toolbar and tree, the file preview subheader and its sixteen-row selection table, breadcrumbs and their folder menus | `files/FileExplorerPane.tsx`, `files/FileBrowserPanel.tsx`, `files/FilePreviewPanel.tsx`, `files/FileBreadcrumbs.tsx`, `files/fileSurfaceChrome.tsx` | L |
| [panel-terminal](panel-terminal.md) | the terminal surface and the thread drawer: height caps, group normalization, the split limit, the sidebar, the close confirmations | `ThreadTerminalDrawer.tsx`, `lib/terminalCloseConfirm.ts`, the terminal action cluster | M |
| [panel-preview](panel-preview.md) | the browser preview surface: chrome row and address bar, the more menu, start page, unreachable and file-not-shown pages, find in page, zoom pill, agent cursor | `preview/PreviewView.tsx` (1153), `PreviewChromeRow.tsx` (302), `PreviewMoreMenu.tsx` (209), `PreviewUnreachable.tsx`, `PreviewFindBar.tsx`, `PreviewEmptyState.tsx`, `previewConstants.ts` | L |

## Gaps in this slice

Screens and components forward-referenced by the specs above but **not**
written here. Each needs its own spec before the screen that holds it can be
ported faithfully.

| Missing spec | Referenced from | Original source | Why it is out |
| --- | --- | --- | --- |
| `panel-pull-request-detail.md` | `pull-requests.md`, `panel-right-tabs.md` | `pullRequest/PullRequestDetailPanel.tsx` (2420) | the brief's PANELS list names tabs, diff, files, terminal and preview; this is a sixth surface and an L on its own |
| `panel-issue-detail.md` | `issues.md`, `panel-right-tabs.md` | `issue/IssueDetailPanel.tsx` (1192) | same |
| the ~17 individual file-preview renderers (PDF, EPUB, Office, notebook, image, font, binary, table, archive, …) | `panel-files.md` "Gaps" | `components/files/preview/*` | `panel-files.md` specifies the selection table that picks between them and the chrome around them, not each renderer's own tree |
| `BrowserDeviceToolbar`, `ServerBrowserSurface`, `BrowserSurfaceSlot`, `PreviewAnnotationSpeech`, `ThreadPreviewMiniPlayer`, `BrowserMockup` | `panel-preview.md` "Gaps" | `components/preview/*`, `components/browser/*` | the two surfaces are a native web-contents view and a streamed-frame canvas with no HTML tree to port; the other three are separate screens |
| the libghostty-vt grid and `PersistentThreadTerminals` | `panel-terminal.md` "Gaps" | the WASM terminal bridge | a renderer, not a laid-out component tree |
| `/settings/providers` | `settings.md`'s nav table | `settings/ProviderSettingsPanel.tsx` and the ~20 `Provider*.tsx` files beside it | another worker's lane, by the brief |

Two further limits that apply to every spec here:

- **No screenshots.** There is no browser in this environment, so nothing was
  verified against a rendered page. Every number, token and string was read
  from source, and each spec ends with a screenshot-review checklist for
  whoever can run the original.
- **Resolved strings.** All user-visible text is given in English, with the
  i18n wrappers (`msg()`, `<T>`, `gt\`\``, `plural`, `select`) resolved.
  Plural and interpolated forms are written as the template with its
  placeholder, for example `<n> merge(s) loaded`.
