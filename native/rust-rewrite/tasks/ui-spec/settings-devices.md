# settings-devices

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.devices.tsx` (6) → `DevicesSettingsPanel`
  (exported from `IntegrationsSettings.tsx`)
- `apps/web/src/components/settings/IntegrationsSettings.tsx` (1724), lines
  860–1092 (`DeviceIntegrationSettings`, `DeviceIntegrationControls`)
- `apps/web/src/components/settings/DeviceSourcesSettings.tsx` (879)
- `DeviceToolVersions`, `DeviceHubSetupStatus`, `AgentDeviceSetupStatus`,
  `DeviceHostUpdates`, `DeviceHostEditor`, `EasDeviceHostEditor`,
  `SimlockDeviceHostEditor`, `deviceHubReadiness`
- `apps/web/src/components/settings/settingsSearch.ts` (4 rows)

Route path: `/settings/devices`. Nav label "Devices".

## Layout

```
SettingsPageContainer
├ SettingsSection id="devices" title "Devices"
│   ├ Use devices            (device-hub, anchor #devices)
│   ├ Agents can use devices (agent-device-access, anchor #devices)
│   └ DeviceHostUpdates      (local host only, when connected)
└ SettingsSection id="device-sources" title "Device sources"
    headerAction = "Add source" menu
    ├ Local simulators row   (device-platform-support)
    ├ one row per configured host (SSH, Expo, Simlock)
    └ the inline editor for the host being added or edited
```

The controls block is keyed on the environment id plus the scope search params,
so switching machines resets any in-flight pending state.

## Devices section

### Use devices — `device-hub`
Server-scoped, setting `enableDeviceSupport`. Description is a sentence with an
embedded version widget: "Open simulators and emulators in the Device panel.
Hub: " followed by `DeviceToolVersions` for the `hub` tool of the local host,
which shows the installed/required versions and carries the version actions:

- an `sm` **"Update"** button (translator context "verb"; label "Updating…"
  while running) when the server supports tool updates and the installed
  versions lack the required one;
- an `sm outline` **"Check versions"** button (label "Checking…" while running)
  when the server supports tool inspection;
- below them, a `role="alert"` 12px `--destructive` line with the failure
  message.

Control: while the hub write is in flight, a compact `DeviceHubSetupStatus`
beside the switch; then a `ScopedSwitch`, `aria-label` "Device hub". It is
disabled without the settings-write scope, in a project or checkout scope, before
the device state loads, without a connected environment, while the hub is busy,
or while any write is pending. Turning it off also sets
`agentAccessEnabled: false`; turning it on marks onboarding complete.

### Agents can use devices — `agent-device-access`
Server-scoped, setting `enableAgentDeviceAccess`. Description: "New agent
sessions can open and drive these devices. agent-device: " plus the same version
widget for the `agent` tool. Control: a compact `AgentDeviceSetupStatus` while
pending, then a `ScopedSwitch`, `aria-label` "Agent device access", disabled
without the write scope, with no connected environment, or (outside a project
scope) before load, while no environment has the hub enabled, or while the hub is
busy. In a project or checkout scope the write is a plain scoped-settings update;
otherwise it is pushed to every environment in scope.

Writes fan out across every environment in scope; a partial failure raises the
toast **"Device settings not saved on all environments"** with `Could not update
<labels>.`

## Device sources section

Header action: an `sm outline` menu trigger with a 14px plus icon, the label
**"Add source"** and a 14px chevron, disabled while the section is disabled or an
editor is open. Items:
- **"Machine over SSH"** — always
- **"Expo Simulators"** — when the server supports EAS hosts
- **"Simlock pool (alpha)"** — when the server supports Simlock hosts *and* the
  Simlock labs flag is on

### Local simulators — `device-platform-support`
Title **"Local simulators"**. Description: "Simulators and emulators installed
on each environment's own machine." with several environments in scope,
otherwise "Simulators and emulators installed on this environment's machine."
Its per-platform entries are iOS (Apple icon) and Android (Android icon), each
showing an availability state with the reason, falling back to **"Not
available"** or **"Not set up on this machine."** The row's action menu holds
**"Refresh"** (and a ⋯ trigger labelled "More").

### Host rows
One per configured host. A row shows the host's label, its target, and per
environment a status from the status table: **"Connected"**, **"Not
available"**, **"Not added"**, plus the pending tone **"Testing connection"**
and the failure **"Can't connect"** with a **"Retry"** action. A shared host
(Expo or Simlock) describes its reach as "Connected or already available locally
on each selected environment." Row actions include **"Edit"**, **"Test
connection"**, **"Details"** and remove.

### Editors
Opening an item or Edit replaces the row area with the matching inline editor —
`DeviceHostEditor` (SSH, with a target picker), `EasDeviceHostEditor` or
`SimlockDeviceHostEditor` (which also takes tokens and a list of environments).
Each is keyed on the host id, knows whether it is new, and closes back to the
list.

Save/remove failures raise the toasts "Device host not saved everywhere" /
"Device host not removed everywhere" / "Device host not saved" / "Expo host not
saved everywhere" / "Expo host not removed everywhere" / "Simlock host not saved
everywhere" / "Simlock host not removed everywhere", and, where a connection
lacks the scope, `This connection cannot change settings on <labels>.`

## States

- **No connected environment** — the switches are disabled and no host updates
  block renders.
- **Loading device state** — the switches stay disabled until loaded.
- **Hub off** — the agent-access switch is disabled (outside a project scope).
- **Hub busy / write pending** — the compact setup-status widget shows beside
  the switch and every control is disabled.
- **Tool out of date** — the "Update" button appears inside the description.
- **Tool update failed** — the destructive alert line under the buttons.
- **Project or checkout scope** — the hub switch is disabled; agent access
  writes the project override instead.
- **EAS / Simlock unsupported** — those Add-source items are absent.
- **Editing** — the Add-source trigger is disabled while an editor is open.
- **Per-environment failures** — the toasts listed above.

## Data

- `useDeviceState(environmentId)` → `{ state, loaded }`, with `state.hosts[]`
  (each with `kind`, `id`, `label`, `tools.hub`, `tools.agent`),
  `state.supportsToolUpdate`, `state.supportsToolInspection`,
  `state.supportsEasHosts`, `state.supportsSimlockHosts`, and the readiness
  derived by `deviceHubReadiness(state)`.
- Commands: `deviceEnvironment.configure({ environmentId, input })` for the two
  switches (with `onboardingCompleted` on enable), and
  `deviceEnvironment.list({ environmentId, input: { updateTool | inspectOnly } })`
  for the version actions.
- Scope: `useEnvironmentScope(environmentId, AuthSettingsWriteScope)` and
  `readEnvironmentScope(...)` before each fan-out write.
- Settings keys: `enableDeviceSupport`, `enableAgentDeviceAccess` (server
  scoped), plus the device-host lists written by the editors.

## Gaps

`DeviceSourcesSettings` is 879 lines and holds three editors, a platform matrix
and a status model. This spec captures its sections, strings and row anatomy;
the editors' own field layouts need a second pass over that file.

## Checklist

1. Two sections: "Devices" and "Device sources".
2. Both switch rows put a version widget inside their description, after "Hub: "
   and "agent-device: ".
3. An out-of-date tool shows an "Update" button there; inspection shows "Check
   versions".
4. Turning the hub off also turns agent access off.
5. The agent-access switch is disabled while no environment has the hub on.
6. A pending write shows a compact setup-status indicator beside the switch.
7. "Add source" is an outline menu with a plus and a chevron, offering SSH
   always and Expo/Simlock only where supported.
8. The "Local simulators" row's description changes with one vs several
   environments in scope.
9. Host rows show per-environment statuses from the fixed wording table.
10. Opening an editor replaces the row area and disables "Add source".
11. Fan-out failures name the environments that failed in the toast body.
