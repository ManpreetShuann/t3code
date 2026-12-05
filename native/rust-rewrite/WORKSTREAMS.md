# Rust parity workstreams

Use `PARITY.md` and the pinned `manpreets-code` baseline as the acceptance
criteria. This map is for assigning work, not a claim of percentage complete.
A synthetic test can validate a contract or failure mode, not replace an
original-client or real-provider end-to-end test. Maintain the detailed
[UI matrix](UI-PARITY.md) and [provider matrix](PROVIDER-PARITY.md);
1:1 coverage is the goal, including ACP Registry and local ACP sources.
For work assignments and external handoffs, use [the task ledger](TASKS.md).

| Workstream | Reference surfaces | Evidence needed before declaring parity |
| --- | --- | --- |
| Startup and trust | `apps/server/src/{auth,environment,bootstrap.ts}`; `apps/desktop/src/{backend,ipc,boot.ts}`; HTTP/RPC auth contracts | Start the original web and mobile clients against Rust; test bootstrap, tickets, session expiry and revocation, scoped remote access/pairing, failure behavior, and no exposure without explicit configuration. Verify desktop launches and shuts down its child cleanly. |
| Chat, composer, transcript | `apps/server/src/{orchestration-v2,ws.ts,persistence}`; renderer thread routes | Send, interrupt and retry through the same clients, verify reconnect ordering and stored history across restarts, and test long history, plan, approvals, attachments and inputs. Compare empty, busy, error and populated screens. |
| Provider runtimes | `packages/effect-codex-app-server`, `packages/provider-*`, `apps/server/src/provider` | On disposable accounts, cover real startup, model selection, text/reasoning/tool events, cancellation, approvals, runtime errors and resumed sessions for each supported provider. Handshake tests alone do not count. |
| Project, Git and worktrees | `apps/server/src/{project,workspace,git,sourceControl,vcs,checkpointing}` | Run project/worktree operations on disposable repositories, including status, dirty-state handling, diffs, review and safe rollback; verify errors and unchanged files when denied. |
| Terminal, previews and attachments | `apps/server/src/{terminal,preview,attachmentStore.ts}`; desktop preview and shell | Test PTY I/O, size, cancellation and cleanup and stream/file limits, then compare terminal, preview and attachment screens and actions. |
| Integrations and background behavior | `apps/server/src/{mcp,mcpApps,scheduledTasks,workflows,issue,pullRequest,relay,peer}` | Cover scoped setup, triggers, reconnects, and failures with controlled test services; verify schedules, approvals and notifications. |
| Native desktop | `apps/desktop/src/{window,updates,settings,permissions,ssh,wsl}` | Provide signed/packaged builds for supported platforms; test hotkeys, focus, dialogs, OS integrations and updates. Capture the target states at matching settings and review keyboard and accessibility behavior. |
| Web and mobile compatibility | `apps/web`, `apps/mobile`, `packages/contracts` | Run pinned unmodified clients through startup and core workflows against Rust; test command/stream shapes, capabilities, permission failures and reconnect/replay. |
| Migration and cutover | `apps/server/src/persistence`; existing server state and desktop settings | Run disposable migration copies, validate row/attachment integrity and rollback without touching real user state. Compare release cold start, memory, responsiveness and request-to-render latency on the same hardware. |

Parallelize only slices with distinct ownership. For each proposed change,
record the original entry point, Rust behavior, compatibility test, and
what is still missing in `PROGRESS.md`. Run `bash tools/check_port.sh`
before publishing; run graphical and real-provider tests separately.
