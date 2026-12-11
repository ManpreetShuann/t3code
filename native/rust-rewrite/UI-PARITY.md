# Native UI acceptance ledger

Reference: `manpreets-code` at `02d727552763da9f5440b9c96271f8152dae2454`.
Electron hosts the web renderer; inspect the original route and rendered controls,
not only RPC contracts or native source filenames. This ledger is an audit starting
point, not a claim of completeness. The [baseline inventory](baseline-inventory.json)
catches route names; it does not identify component states or interactions.

## Evidence and completion

- **State markers:** **Fixture** means native code or a seeded/test-only path exists,
  and is not proof of real data or GUI behavior. **Unverified** means no comparable
  native interaction and capture evidence is recorded here. Use **Passed** only
  per exact target, fixture and platform after both original and native checks.
  Track explicit **Unsupported** differences separately; they are not passes.
- **One row per UI target and state:** carry the family ID below into a test
  record. Add the pinned source path/locator, user-visible name, original
  prerequisites (platform, provider capabilities, permissions, view size, flags),
  initial state, actions, expected state/effect, fixtures, and original/native
  checks. Expand by observed affordance and state, including icons and tooltips.
  A menu hidden by an active permission check is not equivalent to a menu that
  is never implemented. Test default appearance, plus every enabled capability
  variant identified in original source.
- **Interaction gate:** compare visible content/order, pointer and keyboard
  traversal, text entry/IME and paste, focus restore, touch/sizing where applicable,
  accessibility labels/roles and disabled behavior, scroll/resize, and restart
  persistence where appropriate. Cover loading, empty, success, invalid input,
  errors and permission denial if the original exposes them. Verify side effects
  in disposable state; never compare against a user's account or data.
- **Visual gate:** capture both apps with identical content, viewport, fonts,
  scale, theme and window boundary. Use [CAPTURE.md](CAPTURE.md) for the seeded
  launch baseline and [PARITY.md](PARITY.md) for the per-state SSIM threshold,
  mask restrictions and required human review. Include representative focus,
  hover, dialog, responsive and error states instead of one happy-path image.
  Crop or exclude nothing solely to improve a score. Headless tests and passing
  synthetic image tests are not render evidence.
- **Review record:** `family/target/state | platform | reference/native rev | fixture
  and permissions | original evidence | native evidence | compare report | result
  | remaining gap`. Store screenshots and assertions separately. Never include
  session tokens, provider headers, API keys, real paths or accounts.

## First-pass family map

Original source paths below are under `apps/web/src/` unless stated otherwise.
Split each row into independently testable controls and states as it is ported.

| ID | Original anchors | Enumerate and compare | Status at 23977066 |
| --- | --- | --- | --- |
| START | `routes/welcome.tsx`, `routes/pair.tsx`, `routes/connect.tsx`, `routes/connect-agent.tsx`, `routes/approve-agent.tsx`, `routes/guest.tsx` | Entry paths, form validation, staging/loading, pending approvals, success/error navigation; auth/identity boundaries. | Pairing-link exchange, saved bearer, revoke handling and reconnect run headless against the real server (`desktop/src/live`); the GPUI pairing prompt is unverified and the original's routes, approvals and guest flow are not ported. |
| SHELL | `components/AppSidebarLayout.tsx`, `components/Sidebar.tsx`, `components/sidebar/`, `routes/_chat.tsx` | Workspace/sidebar visible/collapsed/resized, project/folder and thread rows, row selection, action menus, search, item order, drag, keyboard navigation and restored widths. | `--app` lists the real server's projects and threads (pinned first, then newest) from `orchestration.subscribeShell`, with select and per-project new-thread; the state follows commands in headless tests only. Live, headless-verified (logic only; graphical unverified): status pills, the archived list, a right-click row menu (pin, mark unread, snooze presets plus custom, unsnooze, archive, delete) and thread.snooze/thread.unsnooze, proven against the real server; snooze menus and wake labels are replayed from values recorded from the original `threadSettled.ts`. No folders, drag-reorder, resizing or sidebar search box (the sidebar Search entry is the command palette in the original); snooze presets ignore the `snoozePresets` setting. |
| ROUTE | `routes/_chat.index.tsx`, `routes/_chat.new.tsx`, `routes/_chat.draft.$draftId.tsx`, `routes/_chat.$environmentId.$threadId.tsx`, `routes/_chat.linked.$viaEnvironmentId.$linkedEnvironmentId.$linkedThreadId.tsx`; `routes/projects.$projectKey.tsx`, `routes/threads.$environmentId.$threadId.tsx` | Empty/home screen, new/draft create and resume, persisted/linked thread opening, environment labels, deep-link and back/forward behavior; missing resources. | Fixture thread response/display only; route parity unverified. |
| CHAT | `components/ChatView.tsx`, `components/chat/ChatHeader.tsx`, `components/chat/MessagesTimeline.tsx`, `components/ChatMarkdown.tsx`, `components/chat/Markdown*` | Breadcrumb/title controls, load older, jump/scroll/focus, user/assistant rows, streaming/final reply, errors, tool decisions/actions, markdown/code/media and links; dense/long transcript. | `--app` draws the real thread stream through `app/chat/`: markdown (headings, lists, tasks, quotes and alerts, tables, links, fenced code with token colours, copy and wrap), user bubbles with attachment chips and long-message folding, assistant rows with hover time and copy, folded work groups ("Ran 3 commands, changed 2 files") with command and diff details, plan and todo cards, checkpoint cards, errors, notices, compaction rows, the "Working for" timer, pending approvals (Decline, Approve, more options) and question cards sent as `runtime-request.respond` and `thread.user-input.dismiss`, and a Load older control that reads `/history`. Row derivation, labels, answers, request bodies, time and history paging are unit-tested headless; the layout is source-derived and graphics, hover and click behaviour are unverified. Also: lucide tool icons (`app/icons.rs`), image thumbnails fetched through `assets.createUrl` signed URLs, digit shortcuts in question cards, an Implement action on proposed plans, per-message revert (restore files or conversation only) over `thread.checkpoint.rollback`, the original empty-state copy, and completion, failure, approval and input toasts from `BackgroundThreadAnnouncer` logic. Gaps: inline code keeps the prose size (GPUI text runs have no per-run size), toasts ignore the in-app notifications setting, no list virtualisation, T3 MCP and integration tool sentences. The Rust server serves `/history` only for its fixture thread.
| COMPOSE | `components/chat/ChatComposer.tsx`, `components/chat/ComposerSurface.tsx`, `components/chat/ComposerPrimaryActions.tsx`, `components/chat/ModelPickerSidebar.tsx`, `components/chat/usePromptSuggestion.ts` | Input, prompt suggestions, model/provider picker, context/attachments, send/edit/retry/cancel affordances, focus and locks, disabled/read-only variants. | Live, headless-verified (logic only; graphical unverified): composer controls bar under the editor with the model/provider picker (`server.getConfig` providers, favorites, search ranking, legacy and sub-provider sections), runtime-mode menu, plan toggle and Send/Stop; sends carry the chosen model and `thread.runtime-mode.set`/`thread.interaction-mode.set`, and new threads carry all three, proven against the real server. Trigger detection, slash items, send-intent keys and the keybinding system are ported with tests (`app/logic/`) and the @ (workspace entries via `projects.searchEntries`), `/` and `$` menu is drawn above the editor with arrow/enter/tab/escape; drafts persist per thread across restarts; a branch strip lists `vcs.listRefs` and checks out through `vcs.switchRef` (local checkout only, proven against the real server). No attachments, paste, context chips, queue/steer, new-worktree mode, PR checkout or ref creation. |
| PANELS | `components/RightPanelTabs.tsx`, `components/DiffPanel.tsx`, `components/DiffPanelShell.tsx`, `components/files/` | Panel tabs, resize/mobile sheet, terminal, diff and review, file and preview actions, selection/scroll state across tabs. | The live chat opens a diff panel from a checkpoint card or the header Changes button: all-turns and per-turn scopes through `orchestration.getFullThreadDiff` and `getTurnDiff`, stacked or split rows with line numbers, token colours, add and delete rows mixed from the theme, per-file collapse, copy path, wrap, hide whitespace and refresh. Parsing, pairing and request bodies are tested headless; rendering is unverified. The panel is a tab strip (`side_panel.rs`, `panel_tabs.rs`) hosting the diff, a Files tab and Terminal tabs (`term-N`, labels per `terminalLabels.ts`). The diff adds Uncommitted, Branch and per-commit scopes over `review.getDiffPreview` and `review.getBranchCommits`. Files lists lazily per directory with expand/collapse all, search and a highlighted read-only preview over `projects.listEntries`, `searchEntries` and `readFile`. Terminals attach through `terminal.attach` with an xterm-subset screen model (`vt.rs`: SGR, cursor addressing, erase, insert/delete, scroll region, alternate screen, scrollback), key encoding and bracketed paste; all of it is tested against scripted frames. Open: review comments, test-file filter, terminal selection and copy, wide characters, file editing and context menus, the Browser, Pull request, Linked items, Device and Side chat tabs, resizing. The older fixture panels are unchanged.
| FIND | `components/CommandPalette*.tsx`, `routes/_chat.settings.keybindings.tsx` | Open, search/results categories, keyboard acceptance/escape, no results, focus restoration and configurable shortcut collisions. | Live, headless-verified (logic only; graphical unverified): the command palette opens from the keybinding rules (mod+k), lists actions, recent threads with jump hints, projects and settings pages, filters with the shared search scorer, `>` actions filter, arrow/enter/escape. The shared scorer is replayed against values recorded from the original `searchRanking.ts`. Not ported: `paletteSearch` typo/word-folding ranking, message-content results, submenus, file and content overlays. |
| WORK | `routes/_chat.issues.tsx`, `routes/_chat.pull-requests.tsx`, `routes/_chat.usage.tsx`, `routes/_chat.workflows.tsx` | Route surface, account/device context, controls and statuses shown by original integrations, disconnected and denied paths. | Unverified. |
| SETTINGS | `routes/_chat.settings.tsx`, `routes/_chat.settings.*.tsx` | Enumerate page and subsection for every original settings route. At minimum: general, appearance, chat, projects, worktrees, threads/archived, source control/diffs, integrations, scheduled tasks, connections/devices/access, diagnostics/maintenance/storage, browser/voice, secrets, labs/beta, about/licenses and fork's snap-shot route. Test persistence and capability gates. | Keybindings: a live editor lists the server's resolved rules, records a shortcut and saves through `server.upsertKeybinding` (replace) and `server.removeKeybinding`, proven against the real server; the native server's `server.getConfig` returns no user keybindings, so saved bindings show only after an edit in the session. Everything else on this row is unverified; a loopback config snapshot does not constitute settings UI. |
| PROVIDERS | `routes/_chat.settings.providers.tsx`, `components/settings/ProviderSettingsPanel.tsx` and ACP matrix below | Scope, setup, model picker integration, per-provider and per-device capabilities/auth/errors. | Native fixture includes Providers, registry browsing and disabled draft create/rename/remove. ACP fixture covers model selection, streaming, Stop and guided load/resume. Live provider integration, full settings and graphical review remain open. |
| NATIVE | `apps/desktop/src/electron/ElectronMenu.ts`, `apps/desktop/src/electron/ElectronUpdater.ts`, `apps/desktop/src/window/DesktopApplicationMenu.ts`, `apps/desktop/src/ipc/methods/updates.ts` | Native shell/menu/shortcuts, title/window controls and native prompts, update progress/download/restart/error and OS differences. | Unverified; opening a GPUI preview is not shell parity. |

## Provider settings and ACP acceptance matrix

See [provider parity](PROVIDER-PARITY.md) for the corresponding runtime gates.

Source paths are under `apps/web/src/components/settings/` except where stated.
Use mock registry, binary/package preparation, protocol sessions and secret inputs
in routine testing. A protocol mock proves only the mocked capability branch;
capture the UI and verify real provider compatibility separately, without copying
credentials or importing real conversations. For each row verify denied/read-only
controls as well as the granted path.

| ID | Original source and observable behavior | Required acceptance examples |
| --- | --- | --- |
| P-DEVICE | `ProviderSettingsPanel.tsx`: device chooser, configuration pending/unavailable, add and refresh, per-instance update/reset/delete confirmations, limited permissions. | Select another device; loading/error/disconnected details remain device-specific; refresh and write actions only where granted; check reset/delete outcomes including managed-files cleanup warning. |
| P-ADD | `AddProviderInstanceDialog.tsx` and `AddProviderInstanceWizardSteps.tsx`: provider choice and more providers, ACP Registry/manual/local command, instance label and accent, back/cancel, add or continue to sign-in. | Exercise the registry selection and both manual branches; missing executable/agent selection keeps Next/Add blocked; preview renders the actual identity to be saved; duplicate/failed write leaves an actionable retry. |
| P-REGISTRY | `AcpRegistrySearchStep.tsx`, `AcpRegistryIcon.tsx`: registry search, results with agent detail, loading/refresh, already-added indicators, downloading binary vs preparing other distributions, manual fallback. `AddProviderInstanceDialog.tsx` links documentation/source for the selected agent. | Compare search, no matching rows and unavailable registry behavior; test stale results vs fresh query, disabled already-added action and prep failure; confirm docs/source open the displayed agent's links only when requested. |
| P-CONFIG | `ProviderInstanceCard.tsx`, `ProviderSettingsForm.tsx`, `ProviderSetupSection.tsx`: enable/config/update/reset state, literal launch arguments, per-instance variables and sensitivity, project overrides; managed installation where advertised (e.g. Antigravity Runtime UI), download/prepare/error. | Compare saved vs draft values, add/remove/reorder arguments as offered, visible override provenance, masked/write-only secrets, binary unavailable/update failures, feature capability hiding. Do not assume all drivers support the same install actions. |
| P-AUTH | `ProviderAuthenticationSection.tsx`, `ProviderWizardAuthenticationStep.tsx`, `ProviderAuthTerminal.tsx`: discovered methods, inputs vs terminal/browser handoff, connecting/checking/signed-in outcomes, no in-app method, session expired. | Test only methods advertised by a synthetic agent; compare pending and retry UI, terminal/browser handoff boundaries, and that secrets do not echo and are not persisted into artifacts. |
| P-MODELS | `ProviderModelsSection.tsx`; composer integration in `../chat/ModelPickerSidebar.tsx`: filter, all enable/disable, favorite, show in picker, custom slug validation/edit/remove/order, empty/no match. | Verify refreshed model capabilities and persisted favorite/visibility/order; compare custom vs built-in restrictions, and selection behavior in the real composer plus no models state. |
| P-SESSIONS | `AcpSessionManagementSection.tsx`: Native sessions, choose project, List sessions/Refresh, Load more, Import/Imported, native Delete confirmation, capability-dependent logout. | Run fixture branches with and without support; compare paging, missing project, disabled/retry states, already-imported handling, destructive confirmation and cancel. Check import creates/resumes the expected T3 thread. |
| P-ACP-PROVIDERS | `AcpSessionManagementSection.tsx`: per-project List providers/Refresh, configured/required, protocol, base URL, write-only headers JSON, save, disable confirmation. | Test hidden/unsupported vs allowed, validation rejects malformed header JSON, delivery does not reveal stored headers, and successful change/disable is reflected after reload. |

ACP session import, provider settings, ACP turns, and agent tool approval are
separate capabilities. Do not mark these rows passed on the strength of a
handshake, provider list, or successful canned chat reply.

Native dark/light palettes, session switching, and a GPUI system-follow mode
are implemented. Persisted preference, platform notification verification,
material effects, and matched captures remain open.
