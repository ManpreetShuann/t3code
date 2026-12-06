# settings-connections

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).
The sibling page `/settings/access` is the same component in its other view; see
[settings-access.md](settings-access.md).

## Original files read

- `apps/web/src/routes/_chat.settings.connections.tsx` (10) →
  `<ConnectionsSettings view="environments" />`
- `apps/web/src/components/settings/ConnectionsSettings.tsx` (1926) — the
  environments branch, from `ConnectionsSettingsContent`'s final return
- `apps/web/src/components/settings/ConnectionsSettings.logic.ts`
- `SavedEnvironmentRows.tsx` (`SavedBackendListRow`,
  `CloudRemoteEnvironmentRows`, `CloudLinkRow`, `LocalEnvironmentMcpUrlRow`)
- `EnvironmentsMap.tsx`, `EnvironmentsMapDetails.tsx`,
  `LinkedEnvironmentsSettings.tsx`, `LoadBalancingSettings.tsx`,
  `PullRequestRoutingSettings.tsx`, `AddEnvironmentDialog.tsx`,
  `FoldedSettingsSection.tsx`, `itemRows.ts`, `ServerUpdateAction.tsx`
- `apps/web/src/components/settings/settingsSearch.ts` (5 rows)

Route path: `/settings/connections`. Nav label "Connections".

## Layout

```
SettingsPageContainer                                  (max-w 896, gap 32)
├ SettingsSection id="this-app" title "This app"        desktop builds only
│   └ LocalEnvironmentSetting
├ SettingsSection #remote-environments title "Environments"
│   titleAction  = Map / List toggle group (only when there is room)
│   headerAction = [server updates action] + Add-environment dialog trigger
│   body = the map, or the list of saved + T3 Connect environments
├ RemoveT3ConnectEnvironmentDialog                      (cloud builds only)
├ LinkedEnvironmentsSettings per peer-link host         list view only
├ LoadBalancingSettings                                 ≥2 environments
└ PullRequestRoutingSettings                            ≥2 environments
```

### "This app" section

Shown only in the desktop app (a desktop bridge exists). Holds
`LocalEnvironmentSetting` — the local backend's own row (registry row
`local-environment` → "Local environment", `desktopOnly`).

### "Environments" section

- **titleAction** — a two-button `ToggleGroup`, `aria-label` "Show environments
  as", with **"Map"** (translator context "view switch: show machines as a
  diagram") and **"List"** (context "view switch: show items as a list"). It
  renders only when the window is wide enough for the map; otherwise the list is
  forced.
- **headerAction** — a 4px-gap row: a `ghost-muted` "update all servers" action
  when any saved server has an update waiting, then the add-environment dialog's
  trigger. The dialog is keyed on its prefill so it resets between targets, and
  it can be opened from a route search param (`routeTarget`) as well as by the
  button.
- **Map view** — `EnvironmentsMap` draws the machines as a diagram; its footer
  carries the anchor id of the `linked-environments` row. Saved environments
  render inside it through `SavedBackendListRow` (with their route list already
  expanded, `initialRoutesOpen`), and T3 Connect machines through
  `CloudRemoteEnvironmentRows` one at a time.
- **List view** — every listed saved environment as a `SavedBackendListRow`,
  then `CloudRemoteEnvironmentRows` for the T3 Connect machines.

Each `SavedBackendListRow` can be enabled/disabled, removed, and given a new
route; the row shows a spinner-style pending state while
`removingEnvironmentId` matches it. Removing a T3 Connect environment goes
through `RemoveT3ConnectEnvironmentDialog` first (it names the environment's
label), and only its confirm removes the saved backend.

### Linked environments

In the list view only, one `LinkedEnvironmentsSettings` section per peer-link
host; with more than one host each section carries that host's label, and the
first one is the settings-search target for `linked-environments` ("Linked
environments", gated `peerLinksOnly`).

### Load balancing — `load-balancing`

A `FoldedSettingsSection` (a section that collapses to a one-line summary with a
control on its header row). Hidden entirely with fewer than two environments.

- **summary** — a sentence built by `summarizeLoadPreferences(...)` when
  balancing is on, else the single word **"Off"** (context "load balancing is
  turned off").
- **control** — a `Switch`, `aria-label` "Automatically balance load", disabled
  until client settings hydrate.
- **body** — a 12px `--muted-foreground` paragraph, 12px horizontal padding
  (16px from 640px up) and 10px vertical: "New threads in shared projects start
  on the machine with the most free CPU and memory, weighted by each machine's
  preference." Then one `EnvironmentRow` per environment — machine icon, label,
  and the transport label as a subtitle — each with a `Select`, `aria-label`
  `<environment> load preference`, disabled while balancing is off:

| weight | label |
| --- | --- |
| 100 | Prefer |
| 50 | Normal (context "load balancing preference") |
| 25 | Less often |
| 0 | Manual only |

### Pull request sharing — `pull-request-routing`

Also a `FoldedSettingsSection`, hidden with fewer than two environments, with no
header control.

- **summary** — `summarizePullRequestRouting(...)`, else **"Off"** (context
  "pull request routing permission").
- **body** — the same paragraph geometry: "Machines you trust here can read PR
  data through each other's source control access. Enable both machines. Read and
  act may use broader permissions than the machine that owns them. This applies
  only to this device." Then one `EnvironmentRow` per environment with a
  `Select`, `aria-label` `<environment> pull request routing`:

| value | label |
| --- | --- |
| `off` | Off (context "pull request routing permission") |
| `read` | Read PRs |
| `read-write` | Read and act |

A rejected write raises the toast "Could not save pull request routing
permission".

## States

- **No desktop bridge** — the "This app" section is absent.
- **Narrow window** — no Map/List toggle; the list is used.
- **Map vs list** — linked-environment sections exist only in the list view.
- **Fewer than two environments** — no load balancing and no PR sharing
  sections.
- **Settings not hydrated** — the load-balancing switch and selects are
  disabled.
- **Balancing off** — the per-machine selects are disabled and the summary reads
  "Off".
- **Server update waiting** — the extra header action appears.
- **Removing an environment** — that row shows its pending state; a T3 Connect
  machine asks for confirmation first.

## Data

- `useEnvironments()` / `usePrimaryEnvironment()` / `environmentCatalog` for the
  machine list, their `entry`, `label`, `serverConfig` and `connection.phase`.
- `environmentCatalog.pullRequestRoutingPermissionsValueAtom`,
  `environmentCatalog.catalogValueAtom`, and the command
  `environmentCatalog.setPullRequestRoutingPermission`.
- Client settings: `loadBalancingEnabled`, `loadBalancingWeights` (a map of
  environment id → weight), written through `updateClientSettings`.
- Saved-backend writes go through the catalog's enable/remove/add-route commands;
  `environmentUpdateStatesAtom` and `serverEnvironment` drive the update
  actions.
- `hasCloudPublicConfig()` gates everything T3 Connect.

## Gaps

`EnvironmentsMap` (the diagram), `SavedBackendListRow`,
`CloudRemoteEnvironmentRows`, `AddEnvironmentDialog` and
`LinkedEnvironmentsSettings` are each substantial components that this spec
describes only by role and strings. A UI worker porting the map or the
add-environment flow needs a second pass over those four files.

## Checklist

1. Desktop builds show a "This app" section above "Environments"; the web build
   does not.
2. The Environments header has a Map/List toggle on wide windows only.
3. The header's right side holds the add-environment trigger, preceded by an
   update-all action when updates are pending.
4. Map view draws the machines as a diagram with saved rows nested inside it;
   list view stacks the same rows.
5. Linked-environment sections appear in list view only, one per peer host.
6. Load balancing and PR sharing sections are absent with one environment.
7. Both are folded sections: a title, a one-line summary, and (load balancing
   only) a switch on the header row.
8. Load balancing's summary reads "Off" when the switch is off.
9. Each machine row shows an icon, label, transport subtitle, and a select.
10. Load preferences read Prefer / Normal / Less often / Manual only.
11. PR sharing options read Off / Read PRs / Read and act.
12. Both explanatory paragraphs are 12px muted text with 10px vertical padding.
