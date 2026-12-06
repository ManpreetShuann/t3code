# settings-access

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).
The sibling page `/settings/connections` is the same component in its other
view; see [settings-connections.md](settings-connections.md).

## Original files read

- `apps/web/src/routes/_chat.settings.access.tsx` (10) →
  `<ConnectionsSettings view="access" />`
- `apps/web/src/components/settings/ConnectionsSettings.tsx` (1926) — the
  `AccessSettings` + `ConnectionsSettingsContent` access branch
- `apps/web/src/components/settings/ConnectionsSettings.logic.ts`
  (`summarizeAuthorizedClients`, `sortDesktopPairingLinks`,
  `sortDesktopClientSessions`, `selectPairingEndpoint`,
  `isServerNetworkAccessible`, `isTailscaleHttpsEndpoint`)
- `AuthorizedClientsSettings.tsx` (`NetworkAccessDescription`,
  `AdvertisedEndpointListRow`, `AuthorizedClientsHeaderAction`,
  `PairingClientsList`), `ConnectDeviceApprovalSettings.tsx`,
  `RevokeConnectDeviceDialog.tsx`, `SavedEnvironmentRows.tsx`
  (`CloudLinkRow`, `LocalEnvironmentMcpUrlRow`), `SessionPermissions.tsx`,
  `EnvironmentIconMenu`, `FoldedSettingsSection.tsx`, `itemRows.ts`
- `apps/web/src/components/settings/settingsSearch.ts` (11 rows)

Route path: `/settings/access`. Nav label "Sharing & access". A link may open
the page on a given machine through the `?machine=<environmentId>` search param
(the MCP wizard does this); the settings layout remounts the page when that
changes.

## Layout

```
SettingsPageContainer
├ environment picker row            (only with more than one candidate)
├ SettingsSection #connections-environment
│   title = the environment's label, else "This machine" (desktop) /
│           "Primary environment"
│   icon  = machine icon (16px)
│   headerAction = ⋯ menu ("More actions for this machine")
│   ├ ManagedByOrganization banner           (managed policy only)
│   ├ Version                                (local-backend management only)
│   ├ Network access + endpoint rows + Tailscale HTTPS + WSL   (desktop)
│   │   or the read-only network-access row
│   ├ CloudLinkRow (T3 Connect, device approval, webhooks, activity)
│   ├ MCP URL                                (primary environment only)
│   ├ Preview tunnel                         (capability-gated)
│   └ <details> "Permissions" → SessionPermissions
├ FoldedSettingsSection #authorized-clients "Authorized clients"
└ ConnectDeviceApprovalSettings              (requests or devices present)
```

With no environment selected the page is one section (`#connections-environment`)
holding a single row: title **"No environment selected"**, description "Connect
an environment to view its settings and access."

### Environment picker

Rendered above the section when more than one environment can be inspected: a
12px-gap-and-a-half (`gap-1.5`) row, 12px horizontal padding (16px from 640px
up), 14px `--muted-foreground` text reading **"Showing access for"** followed by
a small `Select`, auto width capped at 288px (`max-w-72`), `aria-label`
"Environment". Each option shows a 14px machine icon, the environment's scope
label, and, when it is not connected, a 12px muted **"Offline"** tag. Picking a
machine remounts the whole body (keyed on the id), so pairing credentials never
carry across machines.

### The machine section

- **Managed banner** — when the server reports a managed policy, a
  `ManagedByOrganization` block with 12px horizontal padding (16px from 640px)
  and 8px vertical.
- **Version** — title "Version". Description: a running update's progress
  (`ServerUpdateProgress`), else `"<server version> · <display url>"` with
  missing parts dropped, else "Loading…". Control: a `ServerUpdateAction` sized
  `sm` when the client and server versions differ — label `Update to <version>`,
  or **"Retry update"** after a failure, with the server labelled
  `<environment> server` (or just "server"); otherwise, when idle, the
  `LocalVersionStatusLabel` (12px `--muted-foreground`, text from
  `resolveLocalVersionStatusLabel`, subscribed separately so download progress
  does not re-render the page).
- **Network access** — `network-access`, title "Network access", gated
  `localBackendManagementOnly`.
  - *Exposed*: the description is `NetworkAccessDescription` over the default
    advertised endpoint with a count of hidden endpoints and an expand toggle;
    its fallback text is `Reachable at <url>`, else `Exposed on all interfaces.
    Pairing links use <host>.`, else "Exposed on all interfaces."
  - *Local only*: "Limited to this machine." · *Unknown yet*: "Loading…"
  - A failure is shown as a `--destructive` status line under the description.
  - Control: the toggle; when the row cannot be managed it is marked managed
    with the remote-clients policy denial.
  - **Read-only variant** (no desktop bridge, or the connection cannot manage
    the backend): description is one of "This connection cannot view or change
    network exposure." · "Remote access is already configured. Change network
    exposure where the server starts." · "Only this machine can connect. Restart
    with a non-loopback host for remote pairing." · "Network exposure
    information is unavailable." The control, where shown, is a disabled switch
    (`aria-label` "Enable network access") whose tooltip reads "Network exposure
    changes restart the backend and must be controlled where the server process
    is launched."
  - Toggling opens an alert dialog: title **"Enable network access?"** /
    **"Disable network access?"**; body "Let your other devices connect to T3
    Code over the network. Pair devices to give them access. T3 Code will
    restart." / "Devices connected over your local network will disconnect.
    Existing tunnels, such as T3 Connect or Tailscale HTTPS, keep working. T3
    Code will restart."; footer `outline` **"Cancel"** and a default button
    **"Restart and enable"** / **"Restart and disable"**, which shows a small
    spinner and the label **"Restarting…"** while the change runs. Failure
    toasts: "Could not update network access" with "Failed to update network
    exposure."
- **Endpoint rows** — `AdvertisedEndpointListRow` per advertised endpoint, shown
  while the endpoint list is expanded.
- **Tailscale HTTPS** — `tailscale-https`, gated `desktopOnly
  localBackendManagementOnly`. Description, when off: "Use Tailscale Serve to
  expose this backend through a MagicDNS HTTPS URL." Control: a `Switch`,
  `aria-label` "Enable Tailscale HTTPS". Enabling opens a dialog (max 448px)
  with a port input (default 443) and the pending MagicDNS endpoint behind a
  tooltip — placeholder text "Pending MagicDNS endpoint" — and an **"Enable"**
  button with a spinner; disabling opens a confirm whose action is `destructive`
  **"Restart and disable"**. Failure toasts: "Could not set up Tailscale HTTPS"
  / "Could not disable Tailscale HTTPS", with the messages "Failed to configure
  Tailscale HTTPS." / "Failed to disable Tailscale HTTPS."
- **WSL backend** — `wsl-backend`, anchor `#wsl-backend`, gated `desktopOnly
  windowsOnly localBackendManagementOnly wslAvailableOnly`. Three shapes:
  - *load failed*: description "Couldn't load the WSL backend state." with an
    `sm outline` **"Retry"** button ("Retrying…" while busy);
  - *unavailable*: "WSL is unavailable, so Windows is running instead. Turn WSL
    off to clear this preference." with an `sm outline` action;
  - *available*: description "Run the selected WSL distro alongside Windows.
    Projects remain on their current filesystem."; control a small `Select` of
    distros (`aria-label` "WSL backend"), whose default entry reads "Default
    distro" and whose list marks the default with the suffix " (default)";
    sentinel values `backend:default-wsl` and `backend:wsl-off`. While WSL runs,
    an extra row titled **"WSL only"** — "Run only the WSL backend. T3 Code
    restarts when this changes." — with a switch `aria-label` "Run WSL only".
  - Changes confirm through a dialog whose title is one of "Turn off WSL and
    switch back to Windows?" · "Disable WSL backend?" · "Switch WSL distro?" ·
    "Start the WSL backend" · "Run only the WSL backend?" ·
    "Re-enable the Windows backend?", with the matching body paragraph and
    buttons **"Use only WSL"** / **"Run both backends"** / **"Switch to
    Windows"** / **"Disable WSL"** / **"Switch distro"** / **"Restart and
    enable"** / **"Restart and disable"**. Failure toast: "Could not change WSL
    backend" / "Failed to update WSL backend."
- **CloudLinkRow** — T3 Connect: the registry rows `t3-connect` ("T3 Connect"),
  `connect-device-approval` ("Require approval for new devices"),
  `hold-webhooks-while-offline` ("Hold webhooks while offline") and
  `publish-agent-activity` ("Publish agent activity") belong to it. It receives
  the relay read/manage permissions and the current
  `settings.requireConnectDeviceApproval`.
- **MCP URL** — `mcp-url`, only for the primary environment:
  `LocalEnvironmentMcpUrlRow` over the environment's catalog entry.
- **Preview tunnel** — `preview-tunnel`, only when the server reports the
  `previewTunnelSetting` capability. Description: "Lets other devices open this
  machine's local servers: browser tabs loaded on the device, Open on this
  device, and port forwarding. Off: browser tabs stream from this machine."
  Control: a `Switch`, `aria-label` "Allow the preview tunnel", disabled without
  write access, writing `enablePreviewTunnel`. A managed policy denial, or
  `enablePreviewTunnel` being a managed path, marks the row managed with
  `Managed by <organization>.`
- **Permissions** — a native `<details>` block, 12px horizontal padding (16px
  from 640px up). Its summary is a 44px-min row, 14px medium, with the word
  **"Permissions"** and a 12px chevron that rotates 90° when open; the webkit
  marker is hidden and focus shows a 2px inset ring in `--ring`. The body is
  `SessionPermissions` for that environment.
- **Environment icon** — registry row `environment-icon` ("Environment icon")
  lives in the ⋯ menu (`EnvironmentIconMenu`), opened from a 24px `icon-xs
  ghost-muted` button with a 14px ellipsis, `aria-label` "More actions for this
  machine".

### Authorized clients

A `FoldedSettingsSection`, id `authorized-clients`, title **"Authorized
clients"**, shown when the session may read or write access.

- **summary** — `summarizeAuthorizedClients(sessions, pairingLinks)`.
- **collapsedContent** — while collapsed, the newest pairing link alone
  (readable sessions only).
- **control** — `AuthorizedClientsHeaderAction` when the session may write:
  creates pairing links and offers "revoke other clients".
- **body** — a `ScrollArea` with scroll fade and chained scrolling, capped at
  360px (`max-h-[22.5rem]`), test id `authorized-clients-scroll-area`. Inside:
  any access-management error as 12px `--destructive` text in an item row, then
  `PairingClientsList` over the visible pairing links and client sessions.
  Without read access the body is a 12px muted paragraph (16px/12px padding):
  "This connection can create access links but cannot view authorized clients."
- Revoking asks first: `RevokeConnectDeviceDialog` with the title `Revoke
  <device name>?` or **"Revoke all other clients?"**. Success toasts: "Revoked 1
  other client" or the pluralised count, with the body "Other paired clients will
  need a new pairing link before reconnecting." Failures: "Could not revoke
  pairing link" / "Could not revoke client access" / "Could not revoke other
  clients", with "Failed to revoke pairing link." / "Failed to revoke client
  access." / "Failed to revoke other clients."

### Connect device approval

`ConnectDeviceApprovalSettings` renders below when the session may read access
and there is at least one pending request or approved device.

## States

no environment selected · one candidate (no picker) · several candidates (picker,
offline tags) · managed by an organization · version matched vs update available
vs update running vs failed · network access exposed / local only / loading /
error / read-only / restarting · Tailscale off / enabling / on / disabling · WSL
load error / unavailable / available / WSL-only · preview tunnel managed or
unwritable · authorized clients collapsed / expanded / read-only / error ·
pending device requests.

## Data

- `useAccessEnvironment(selectedId)` → the candidate list and the chosen
  environment (`label`, `entry`, `serverConfig`, `connection.phase`).
- Permission gates derived from the session scopes: read/write access, local
  backend management, relay read/manage, write access for the switches.
- Atoms: `desktopNetworkAccessStateAtom` (+`refreshDesktopNetworkAccessState`),
  `desktopWslAccessStateAtom` (+`refreshDesktopWslState`),
  `environmentUpdateStatesAtom`, `useDesktopUpdateState()`, `authEnvironment`
  access-change subscription, `useEnvironmentSessionState`.
- Writes: `useUpdateEnvironmentSettings(environmentId)` for
  `enablePreviewTunnel` and `requireConnectDeviceApproval`; desktop-bridge calls
  for network exposure, Tailscale Serve and the WSL backend; the auth service for
  pairing links and revocations.
- Managed policy: `managedCapabilityDenial(policy, capability)` and
  `isManagedSettingPath(policy, path)`.

## Gaps

`AuthorizedClientsSettings`, `ConnectDeviceApprovalSettings`, `CloudLinkRow`,
`LocalEnvironmentMcpUrlRow` and `SessionPermissions` are described here by role,
strings and placement only. Each is its own sizeable component; porting the
pairing-link list or the T3 Connect block needs a second pass over those files.

## Checklist

1. With several machines, a "Showing access for" row with a ≤288px select sits
   above the section; offline machines are tagged "Offline".
2. The section title is the machine's label (or "This machine"), with a 16px
   machine icon and a ⋯ button on the right.
3. A managed machine shows the organization banner as the section's first block.
4. The Version row reads `<version> · <url>` and offers an update button only on
   a mismatch.
5. Network access describes the current exposure with the exact fallback
   sentences, and errors show in destructive text under it.
6. Toggling network access asks first and the confirm button reads "Restart and
   enable"/"Restart and disable", becoming "Restarting…".
7. Tailscale's enable dialog has a port field and the pending MagicDNS endpoint.
8. On Windows the WSL row offers a distro select whose default is marked
   "(default)", plus a "WSL only" row while WSL runs.
9. The preview-tunnel row is present only with the capability and reads
   "Managed by <org>." when policy-locked.
10. "Permissions" is a disclosure whose chevron rotates 90° and whose summary row
    is at least 44px tall.
11. Authorized clients is a folded section with a summary, a create-link action,
    and a 360px-capped scrolling list.
12. Without read access the clients body is the single sentence about creating
    links only.
