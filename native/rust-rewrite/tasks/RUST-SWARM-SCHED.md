# RUST-SWARM-SCHED: scheduled tasks and workflows

- **ID:** RUST-SWARM-SCHED
- **State:** ready for review
- **Branch:** `swarm/scheduled`
- **Base SHA:** `e3ecbca9`

## Changed files

- `server/Cargo.toml`, `Cargo.lock`: `jiff = "1"` (1.1.0, new: time
  zones and DST for wall-clock schedules) and `getrandom = "0.3"` (0.3.4,
  already in the lock through `tempfile`/`uuid`: webhook tokens).
- `server/src/services/scheduled.rs`: the family entry. Method table with
  scopes, `ScheduledServices`, `ScheduledOptions`, the per-state-directory
  registry behind the free `dispatch`.
- `server/src/services/scheduled/`
  - `decode.rs`: payload decoding helpers (trim, literals, safe integers).
  - `input.rs`: request payloads as the original contracts decode them.
  - `schedule.rs`: schedules, webhook options, `nextScheduledRunAt`,
    `isSameSchedule`.
  - `time.rs`: `Clock`, JavaScript `toISOString`, ISO-with-offset parsing.
  - `store.rs`: SQLite store (`scheduled_tasks`,
    `scheduled_task_webhook_deliveries`, `scheduled_task_webhook_pending`,
    the original's columns and SQL).
  - `host.rs`: `RunHost`, the boundary to orchestration, and
    `NoOrchestration`, the port's default.
  - `tasks.rs`: `ScheduledTaskService` methods and the list broadcaster.
  - `workflows.rs`: the Labs gate and the definitions folder.
- `server/tests/services_scheduled.rs` (25 tests) and
  `server/tests/fixtures/scheduled_wire.json` (pinned wire samples).

No existing module was edited.

## Methods and behavior

| Method | Scope | Behavior |
| --- | --- | --- |
| `scheduledTasks.subscribe` | orchestration:read | `{tasks, timeZone}` now, then again after every change from any connection. `webhook` is left out for a session without orchestration:operate. |
| `scheduledTasks.upsert` | orchestration:operate | Ids from `id`, `scheduled-task:<commandId>` or a UUID; replays keep history; thread mode and binding rules; destination thread checked through `RunHost`; schedule kept or restarted; past one-time run refused; webhook token minted once and kept; signature secret from `secret` or a spent `secretRef`. |
| `scheduledTasks.setEnabled` | orchestration:operate | Pauses (no next run) or resumes from now. |
| `scheduledTasks.delete` | orchestration:operate | Removes the task and its delivery log; a missing task still succeeds. |
| `scheduledTasks.runNow` | orchestration:operate | Reserves the task, marks it running, launches a thread or queues on the bound one through `RunHost` (following a thread that moved project, two retries), binds the first thread of a `continue` task, records the run. A refused dispatch is a failed run in the returned task, as in the original. |
| `scheduledTasks.rotateWebhookToken` | orchestration:operate | New token for a webhook task not recreated since it was read. |
| `scheduledTasks.listWebhookDeliveries` | orchestration:operate | Newest first, legacy outcomes only unless `acceptAnyOutcome`, `pendingWindow` from the pending table. |
| `scheduledTasks.getWebhookDelivery` | orchestration:operate | Detail with query, headers, body and rendered prompt. |
| `workflows.subscribe` | orchestration:read | Off: the empty list. On: with `definition {revision, problem}`, sent again whenever it changes. |
| `workflows.counts` | orchestration:read | Zeros; on, sent again whenever the definitions change. |
| `workflows.get` | orchestration:read | Off: the original's off error. On: "Workflow run X was not found." |
| `workflows.about` | orchestration:read | Off: the off error. On: no runs or questions. |
| `workflows.getDefinition` | filesystem:read | Off: the off answer. On: the files in `<state>/workflows`, each with its problem, misnamed code files, revision and joined problem. |
| `workflows.saveDefinition` | terminal:operate | Off or a bad name: refused as the original. A valid name: refused as a file that does not load (`NO_ENGINE`); nothing is written. |
| `workflows.deleteDefinition` | terminal:operate | Off or a bad name: refused. Otherwise deletes the file, rescans and reports. |

Payloads decode before the scope check, as in the original RPC server.

## Deliberate differences from the brief or the original

- Webhook tokens are stored in plain text and the path is shown on every
  list to operate sessions. That is what the original does (the brief
  said hash-only, shown once).
- Storage is `<state_dir>/scheduled-tasks.sqlite`, not the original's
  shared `statev2.sqlite`. Same tables and columns.
- Definitions live in `<state_dir>/workflows`, and the Labs switch is
  read from `<state_dir>/settings.json` (`workflowsEnabled`), not the T3
  home's `userdata/settings.json`.
- A malformed payload returns a tagged `ScheduledTaskError` or
  `WorkflowRequestError`. In the original, it is a defect, which `Dispatch`
  cannot express.

## Commands and results

From `native/rust-rewrite`:

```sh
cargo fmt --all                                                         # clean
cargo clippy --locked -p t3-native-server --all-targets -- -D warnings  # no warnings
cargo test --locked -p t3-native-server                                 # 359 passed, 1 ignored
git diff --check                                                        # clean
```

Before: 322 passed, 1 ignored. After: 359 passed, 1 ignored (12 unit
tests in `scheduled/`, 25 in `tests/services_scheduled.rs`).

Wire shape: `tests/services_scheduled.rs::wire_samples_match_the_pinned_fixture`
builds one response per method (21 samples, 15 methods: successes, stream
frames, a `ScheduledTaskError`, an `EnvironmentAuthorizationError`, a
`WorkflowRequestError`) and compares them to the fixture (token and temp
directory replaced). Re-bless with `T3_BLESS_FIXTURES=1`. The fixture was
decoded with the original contracts. The script is kept out of the repo in
`/tmp/scheduled-schema/decode.mjs`. It takes each RPC's success, stream
element or error schema from `WsRpcGroup` in
`/home/claude/t3code/packages/contracts/src/rpc.ts`, decodes strictly
(`onExcessProperty: "error"`), encodes back and requires the same JSON:

```sh
cd /home/claude/t3code/packages/contracts
node /tmp/scheduled-schema/decode.mjs \
  /home/claude/wt-scheduled/native/rust-rewrite/server/tests/fixtures/scheduled_wire.json
# ok for all 21 samples, both negative controls refused (extra field,
# wrong type): "21 samples, 15 methods, 0 failures"
```

## Remaining gaps

- No orchestration engine: `NoOrchestration` refuses thread launch/send
  and thread lookup, so `runNow` records a failed run and a save naming a
  thread fails with "Could not read the destination thread." The
  integrator supplies a real `RunHost`.
- Not ported: the due-run poller (`runDueTasks`, missed-run rescheduling,
  queued-occurrence skip), `watchRunOutcome` (outcome of a dispatched turn,
  spent one-time tasks), the webhook HTTP route and `triggerWebhook`
  (verification, dedupe, coalescing, rate limits, delivery logging), relay
  webhook URLs (`url` is always null), managed policy (webhook block, runtime
  ceiling), `resolveWorkspaceStrategy` (scratch or non-Git projects), thread
  deletion and move hooks (`deleteForThread` on thread deletion,
  `moveThreadTasks`).
- Workflows: no TypeScript definition loader or engine, so no file loads,
  no save succeeds, and there are no runs; no file watcher (the folder is
  rescanned on each workflows request); `T3CODE_WORKFLOWS` override and
  single-file mode; a Labs switch toggled while a subscription is open is
  not pushed to it.
- `missing_scope` (seam) sends `requiredPermission` equal to the scope. The
  original maps legacy parents (for example `filesystem:read` is required
  as `orchestration:read`).

## Integration notes

- Streams: `scheduledTasks.subscribe`, `workflows.subscribe`,
  `workflows.counts`. All end only when the client drops the receiver.
- Shared state: one `ScheduledServices` per state directory holds the
  store, the change broadcaster, the run reservations and the workflows
  folder. The free `services::scheduled::dispatch` keeps one per
  `ctx.state_dir` in a process-wide registry with the default options. To
  plug in orchestration, build
  `Arc::new(ScheduledServices::new(state_dir, ScheduledOptions { clock, time_zone, host }))`
  once at startup, hold it in the server state, and call its `dispatch`
  in place of the free function. Nothing is per connection.
