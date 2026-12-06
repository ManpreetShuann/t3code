# settings-maintenance

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).

## Original files read

- `apps/web/src/routes/_chat.settings.maintenance.tsx` → `MaintenanceSettingsPanel`
- `apps/web/src/components/settings/SettingsPanels.tsx` lines 2345–2485
- `apps/web/src/components/settings/StorageSettings.tsx` (954) —
  `StorageCleanupSections`, `RetentionControl`, `CleanupSection`,
  `CleanupResults`, `lastRunSummary`, `StorageCleanupScopeNotice`
- `apps/web/src/components/settings/BackgroundActivitySettings.tsx` (489)
- `apps/web/src/components/settings/FoldedSettingsSection.tsx`,
  `DatabaseStorageNotice.tsx`
- `apps/web/src/components/settings/settingsSearch.ts`

Route path: `/settings/maintenance`. Scoped page (scope sentence shown). Old
links to `/settings/storage` redirect here. The nav highlights this row while
`/settings/diagnostics` is open.

## Component tree

```
SettingsPageContainer
├ SettingsSection id="updates"             "Updates"
│   ├ SettingsRow "Provider update checks"              #provider-update-checks
│   └ SettingsRow "Continue threads after restarts"     #continue-threads-after-server-update
├ SettingsSection id="background"          "Background activity"
│   ├ SettingsRow "Background activity"                 #background-activity
│   └ SettingsRow "Keep awake while agents work"        #keep-awake-while-agents-work
├ StorageCleanupSections
│   ├ SettingsSection id="storage-artifacts"  "Artifacts and logs"
│   │   ├ SettingsRow "Delete old browser artifacts"
│   │   └ SettingsRow "Delete old rotated logs"
│   ├ SettingsSection id="storage-cleanup"    "Cleanup" (variant plain)
│   │   ├ SettingsGroup → SettingsRow "Delete now"      #storage-delete-now
│   │   └ FoldedSettingsSection id="storage-cleanup-last-run"  "Last run"
│   └ DatabaseStorageNotice                  (appended last, may be empty)
└ SettingsSection id="diagnostics-section" "Diagnostics"
    └ SettingsRow "Diagnostics"                         #diagnostics
```

In a project or checkout scope `StorageCleanupSections` renders nothing at all.
When no connected environment supports storage cleanup, the "Artifacts and logs"
section renders as a plain section holding only `StorageCleanupScopeNotice`.

## Rows

**Provider update checks** — `ScopedSwitch`, `aria-label` "Check provider
versions", setting key `enableProviderUpdateChecks`. Description: "Check
installed provider CLIs for newer available versions and fetch model catalog
updates. When off, new models may not appear." Reset `aria-label` "Reset provider
update checks to default".

**Continue threads after restarts** — `ScopedSwitch`, `aria-label` "Continue
threads after restarts", key `continueThreadsAfterServerUpdate`. Description:
"Automatically resume interrupted threads after an update, crash, or machine
restart on the selected environments." With no connected target the switch is
**disabled** and the row's status line reads "All selected connected
environments must support restart continuation." Reset `aria-label` "Reset
continue threads after restarts to default".

**Background activity** — title is the registry title plus a `PolicyTooltip`
(`icon-micro ghost-muted`, 14px `Info`, `aria-label` "Background policy
details") whose tooltip reads: "This shared policy gates background work such as
Git refreshes and provider health probes after their individual intervals
elapse."

Control: a Select `size="sm"`, width 100% / 160px (`sm:w-40`), `aria-label`
"Background activity profile", with options "Balanced", "Performance", "Battery
saver" and "Advanced". The Advanced item is **disabled** unless exactly one
environment is selected, and its label becomes "Advanced (one environment)"
then. Picking Advanced in an environment scope opens the advanced dialog instead
of writing a value. While the profile is Advanced and one environment is
selected, an `icon-sm outline` button with a 16px `Settings` icon follows the
select (`aria-label` "Configure advanced background activity", tooltip
"Configure background activity"). Trigger reads "Mixed" when targets differ.

Description is derived, not fixed:
- Advanced: "Uses custom intervals. Shared policy: `<Balanced|Performance|Battery
  saver>`."
- balanced: "Pauses probes for idle clients, locked hosts, or low power mode."
- battery-saver: "Also pauses background probes when the host or client is on
  battery."
- performance: its own description string from
  `BACKGROUND_ACTIVITY_PROFILE_DESCRIPTIONS.performance`.

Reset `aria-label` "Reset background activity to default".

**Advanced background activity dialog** (opened from the row): heading
"Background Activity", subtitle "Tune the shared power policy and the background
intervals that feed it." Rows: "Shared policy" ("Controls whether background
work may run after a subscribed interval fires.", `aria-label` "Shared
background policy"); "Git fetch interval" ("Refresh remote branch status in the
background."); "Provider health interval"; "Host power monitor" ("Poll host power
state while clients are active."); "Idle host monitor" ("Poll host power state
when no foreground client is active."). Each interval is a number field with
`Decrease <label>` / `<label> in seconds` / `Increase <label>` labels and the
word "seconds" after it. Footer buttons: **"Reset all"** and **"Done"**. The
registry's `git-fetch-interval` row ("Git fetch interval", environment-only)
lives inside this dialog and anchors to `#background-activity`.

**Keep awake while agents work** — `ScopedSwitch`, `aria-label` "Keep awake while
agents work", key `keepAwakeWhileAgentsWork`. Description: "Stop the computer
from going to sleep while agents are working, and let it sleep once they finish.
Closing a laptop lid still puts it to sleep." Reset `aria-label` "Reset keep
awake while agents work to default".

**Delete old browser artifacts** / **Delete old rotated logs** — both
`serverScoped` with `managedPaths`
`storageCleanup.browserArtifactsAfterDays` / `storageCleanup.logsAfterDays`, so
an administrator can lock either. Descriptions: "Delete saved browser captures
after this many days. Older capture links will no longer open." and "Delete
inactive rotated log files after this many days. Current logs are kept." With
more than one target selected and values that differ, the status line reads
"Mixed across selected machines" (debounced 300ms so it does not flicker while
targets change). Each row's height animates when the control grows.

Control = `RetentionControl`: a flex row, 12px gap, holding either

- **on**: a `NumberField size="sm"` (min 1, max 3650, step 1) with a decrement
  button (`aria-label` "Decrease `<label>`"), a right-aligned input
  (`aria-label` "`<label>` in days", 5 characters wide), the pluralised unit
  "day"/"days" (11px, `aria-hidden`), an increment button (`aria-label`
  "Increase `<label>`"), followed by the Switch; or
- **off**: the word **"Off"** (12px `--muted-foreground`) followed by the Switch.

The Switch carries the row's label as its `aria-label`. Turning a rule on opens
a draft and focuses the field without saving (saving an age can start a sweep);
the age commits on `Enter` or when focus leaves the whole control. `Escape`
cancels a held draft and is swallowed so the settings modal stays open. A
mouse-down on the switch does not move focus, so switching off never saves a
half-typed age first.

**Delete now** — `outline sm` button whose label is **"Delete now"**, or
**"Deleting…"** while a sweep runs. Disabled while pending, when no cleanup rule
is on, or when no target allows it. Description: "Turn on a cleanup rule to use
this." when no rule is on; otherwise one line per environment (prefixed
`"<label>: "` when more than one environment supports cleanup) summarising what
that rule would delete. Failures raise error toasts: "Cleanup failed on
`<label>`" with the first failure's reason, or "Could not run cleanup on
`<label>`" with the raw failure.

**Last run** — a `FoldedSettingsSection` titled **"Last run"**, header inside,
shown only once some environment has a report. Its summary line counts what the
last sweep removed across environments; expanding it shows one `CleanupResults`
block per environment, grouping entries under "Machine", "Project", "Folder" and
"Thread" headings, with per-kind names falling back to "Worktrees", "Rotated
logs" or "Browser artifacts" and pluralised counts.

**Diagnostics** — control is an `outline sm` button labelled **"View
diagnostics"** that links to `/settings/diagnostics?machine=<environmentId>`.
Description: "Inspect processes, resource use, and logs on this environment."
when exactly one environment is in scope, otherwise "Inspect processes, resource
use, and logs on one environment at a time."

## States

- **Project/checkout scope:** no storage sections at all; the rest of the page
  renders with device-preference rows read-only per settings.md.
- **No connected environment:** the restart-continuation switch is disabled with
  its status sentence; cleanup rows show the scope notice; "Delete now" is
  disabled.
- **Cleanup unsupported:** "Artifacts and logs" becomes a plain section with the
  notice and no controls.
- **Mixed machines:** retention rows show the "Mixed across selected machines"
  status; the profile select shows "Mixed".
- **Managed paths locked:** the retention control is inert at 50% with "Managed
  by `<organization>`."
- **Pending sweep:** button text "Deleting…", button disabled.
- **Database storage notice** renders after everything else, and only for
  environments reporting the `databaseStorage` capability, so the page does not
  jump while machines answer.

## Interactions

- Switches write immediately; number fields commit on `Enter` or focus-out, and
  `Escape` cancels.
- "Delete now" runs a cleanup on every allowed target in parallel and reports
  per-environment failures as toasts.
- "View diagnostics" navigates within the modal, carrying the selected machine;
  the nav keeps Maintenance highlighted.
- The advanced dialog is modal; `Esc` closes it without closing settings.

## Data

Settings keys: `enableProviderUpdateChecks`, `continueThreadsAfterServerUpdate`,
`keepAwakeWhileAgentsWork`, `backgroundActivity` (a record: shared profile plus
the four intervals), `storageCleanup.browserArtifactsAfterDays`,
`storageCleanup.logsAfterDays` and the worktree-cleanup keys shown on
`/settings/worktrees`.

Beyond settings this page calls the environment's storage-cleanup command (the
"Delete now" sweep) and reads back its report, and reads
`serverConfig.environment.capabilities.databaseStorage`. The sweep is an atom
command per environment; interruption is distinguished from failure
(`isAtomCommandInterrupted`) and is not reported as an error.

## Checklist

1. Section order: Updates, Background activity, Artifacts and logs, Cleanup,
   (database notice), Diagnostics.
2. "Cleanup" is a plain-variant section: its "Delete now" row sits in its own
   bordered group, and "Last run" is a separate fold below it.
3. Retention control shows number + "days" + switch when on, and the word "Off"
   with the switch when off.
4. Number field is 5 characters wide, right-aligned, with stepper buttons either
   side of the group.
5. Turning a retention rule on focuses the field and saves nothing until commit.
6. "Delete now" is an outline button that reads "Deleting…" while running and is
   disabled with no rules on.
7. Background-activity title carries the info-icon policy tooltip.
8. "Advanced" profile item is disabled outside a single-environment scope and
   reads "Advanced (one environment)" there.
9. The gear button beside the profile select appears only for Advanced in an
   environment scope.
10. Restart-continuation row shows its status sentence and a disabled switch
    with nothing connected.
11. Diagnostics row's button says "View diagnostics" and carries the machine in
    the link.
12. Storage sections vanish entirely in a project scope.
