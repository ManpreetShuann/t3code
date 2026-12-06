# settings-labs

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.labs.tsx` (4) → `LabsSettingsPanel`
- `apps/web/src/components/settings/LabsSettingsPanel.tsx` (453)
- `apps/web/src/components/settings/settingsSearch.ts` (10 rows for this page)
- `apps/web/src/routes/_chat.settings.beta.tsx` — the old `/settings/beta`
  route is a stub; `_chat.settings.tsx` redirects it to `/settings/labs`.

Route path: `/settings/labs` (nav label "Labs", at the bottom of the nav).

## Layout

```
SettingsPageContainer                       (max-w 896, gap 32)
└ SettingsSection id="beta" title "Beta"
  ├ Boring sidebar (group by project)        device preference
  │   └ nested: Two-line folder rows         (only while the parent is on)
  ├ Guest links                              server-scoped
  ├ Linked environments                      server-scoped
  ├ Workflows                                server-scoped
  ├ Skipped runs kept                        server-scoped (Workflows on only)
  ├ Suggest next prompt                      server-scoped
  ├ Simlock device hosts (alpha)             server-scoped
  ├ Fast worktree checkout                   server-scoped, capability-gated
  └ Agent feedback                           server-scoped, capability-gated
```

The section heading is the single word **"Beta"**. Every row is a standard
`SettingsRow` (title 14px `--foreground`, description 12px
`--muted-foreground`, control right-aligned; see settings.md for the stacked
layout below the 512px container query).

## Rows

### Boring sidebar (group by project) — `boring-sidebar`
Device preference (no scope switcher). Description: "Group sidebar threads into
project folders. Pinned threads stay on top, and Snoozed and Settled stay below
the folders." Control: plain `Switch`, `aria-label` "Boring sidebar (group by
project)". Setting `boringSidebarEnabled`.

While on, the row grows a **nested child block**: `margin 8px top / 8px bottom`,
a 2px left border at `--border/60`, 12px inline-start padding (`ps-3`), holding
the child row below. In RTL the border and padding flip (logical `ps`).

### Two-line folder rows — `boring-sidebar-multiline`
Child of the above; same anchor (`#boring-sidebar`). Device preference. Its own
padding is zeroed horizontally and set to 8px vertical (`px-0 py-2 sm:px-0`), so
it sits flush inside the nested block. Description: "Show folder threads on two
lines: the title, then the items you place on the sidebar thread card in
Appearance." Control: `Switch`, `aria-label` "Two-line folder rows". Setting
`boringSidebarMultilineRows`.

### Guest links — `guest-links`
Two variants:

**Signed out of T3 Connect** (only in builds with a cloud public config, and
only once Clerk has reported `isSignedIn === false`): description "Share a thread
with a guest who watches it live in a browser and sends messages you approve.
Sign in to T3 Connect to use guest links." Control: `outline sm` **"Sign in"**
button opening the T3 Connect auth prompt.

**Otherwise**: server-scoped `ScopedSwitch` on `guestSharingEnabled`,
`aria-label` "Guest links". Description, with one inline link:

> Share a thread with a guest who watches it live in a browser and sends
> messages you approve. Needs T3 Connect: sign in and link this machine in
> **Sharing & access** (link → `/settings/access`, underlined with 2px
> underline offset). Turning it off stops every guest link.

A managed policy that denies the `connect` capability marks the row managed —
but only while the setting is **on**, so turning it off always stays possible.
The managed denial renders the usual inert-control tooltip (settings.md).

### Linked environments — `linked-environments-beta`
Server-scoped `ScopedSwitch` on `linkedEnvironmentsEnabled`, `aria-label`
"Linked environments". Description with one inline link:

> Let agents here work on your other machines, and theirs here. Turn it on for
> each machine, then link them in **Connections** (→ `/settings/connections`).
> While off, nothing new starts over a link; running tasks finish.

### Workflows — `workflows-beta`
Server-scoped `ScopedSwitch` on `workflowsEnabled`, `aria-label` "Workflows".
Description: "Run multi-step workflows from files in the workflows folder of this
server's T3 home. Open them from the command palette. While off, nothing in that
folder runs; runs wait until it is on again."

### Skipped runs kept — `workflow-skipped-runs`
Rendered only while `workflowsEnabled`. Anchor `#workflows-beta`. Server-scoped.
Description: "How many skipped runs each workflow keeps in its history. Older
skipped runs are deleted; runs that did something are always kept."
Control: a 96px-wide (`w-24`) small `NumberField`, integers only, min 0, max
`MAX_WORKFLOW_SKIPPED_RUNS_KEPT`, no thousands grouping, `aria-label` "Skipped
runs kept", committed on blur or Enter. With mixed targets the value is empty and
the placeholder reads **"Mixed"**. A reset button (`aria-label` "Reset skipped
runs kept to default") appears whenever the value is mixed or differs from
`DEFAULT_WORKFLOW_SKIPPED_RUNS_KEPT`.

### Suggest next prompt — `prompt-suggestions-beta`
Server-scoped `ScopedSwitch` on `promptSuggestionsEnabled`, `aria-label`
"Suggest next prompt". Description: "Show a predicted next message in the empty
composer after a Claude or Codex turn. Tab uses it. Each is an extra cached
request on your plan. Needs Codex 0.165+. Claude threads update on restart."

### Simlock device hosts (alpha) — `simlock-hosts`
Server-scoped `ScopedSwitch` on `simlockDeviceHostsEnabled`, `aria-label`
"Simlock device hosts" (the registry title keeps the "(alpha)" suffix).
Description with two links — an external one on the word **Simlock**
(`https://incubator.callstack.com/simlock/`, new tab) and an internal one on
**Devices** (→ `/settings/devices`):

> Let the Device panel lease simulators and emulators from your own **Simlock**
> pool, added in **Devices**. An alpha that may change or break. T3 Code never
> installs Simlock.

### Fast worktree checkout — `worktree-fast-checkout`
Hidden unless the scope is machine-wide (not a project or checkout scope), at
least one environment is connected, and **every** connected environment reports
`serverConfig.environment.capabilities.fastWorktreeCheckout === true`.
Server-scoped `ScopedSwitch` on `fastWorktreeCheckout`, `aria-label` "Fast
worktree checkout". Description (note the curly apostrophe in "Git’s"): "On a
Mac, clone new worktrees from a checkout cached in the T3 home folder instead of
writing every file. Uses Git’s normal checkout when it can’t. Turning it off
deletes the cache."

### Agent feedback — `agent-feedback`
Same visibility gate, on `capabilities.agentFeedback`. Server-scoped. Control: a
small `Select`, full width stacked and 160px (`sm:w-40`) from 640px up,
`aria-label` "Agent feedback", popup aligned to the trigger's end edge and not
width-matched, items with no check indicator. Setting `agentFeedback.mode`.

| value | label | description (becomes the row description) |
| --- | --- | --- |
| `off` | Off | Agents send no feedback to the T3 team. |
| `on-request` | When I ask | When you ask, agents show you a short report about T3 Code and send it to the T3 team if you approve. |
| `auto` | Automatic | Agents also report T3 Code problems they hit on their own, such as a T3 tool that failed. |

With mixed targets the trigger reads **"Mixed"** and the description becomes
"The selected machines use different agent feedback modes."

## States

- **Default**: nine rows at most; the nested multiline row, the skipped-runs row,
  the fast-checkout row and the agent-feedback row are each conditional.
- **Signed out of T3 Connect**: the guest-links row shows a "Sign in" button.
  While Clerk is still loading (`isSignedIn === undefined`) the switch variant
  shows.
- **Managed**: guest links can be marked managed by a `connect` policy denial;
  the switch goes inert with the shared tooltip.
- **Mixed targets**: "Mixed" in the number field's placeholder and in the select
  trigger, plus the mixed description sentence for agent feedback.
- **Project / checkout scope**: the two capability-gated rows disappear
  (server-scoped rows otherwise show their scope markers as in settings.md).

## Data

Settings keys written: `boringSidebarEnabled`, `boringSidebarMultilineRows`
(device), `guestSharingEnabled`, `linkedEnvironmentsEnabled`, `workflowsEnabled`,
`workflowSkippedRunsKept`, `promptSuggestionsEnabled`,
`simlockDeviceHostsEnabled`, `fastWorktreeCheckout`, `agentFeedback.mode`.
Reads: `useScopedSettings`, `useScopedSettingsMixed(["agentFeedback"])`,
`useSettingsScope().connectedEnvironments[].serverConfig` for capabilities and
managed policy, `usePrimaryManagedPolicy()` outside a scope, Clerk `useAuth()`
for sign-in state. No page-specific RPC.

## Checklist

1. One section titled "Beta" with every row in the order listed.
2. Turning the boring sidebar on reveals an indented child row with a 2px left
   rule at 12px padding.
3. The child row has no horizontal padding of its own and 8px vertical padding.
4. Guest links shows a "Sign in" outline button when signed out of T3 Connect,
   otherwise a switch.
5. "Sharing & access", "Connections", "Devices" and "Simlock" are underlined
   links inside their descriptions, with a 2px underline offset.
6. The skipped-runs row appears only while Workflows is on, with a 96px number
   field and a reset button when it is off-default.
7. The number field shows "Mixed" as a placeholder across mixed targets.
8. Agent feedback is a 160px select whose chosen mode's sentence becomes the row
   description.
9. Fast worktree checkout and Agent feedback are absent unless every machine in
   scope reports the capability.
10. Every server-scoped row carries the scope markers described in settings.md.
