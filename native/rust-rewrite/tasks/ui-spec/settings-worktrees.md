# settings-worktrees

Shell and row geometry: [settings.md](settings.md). Pixels: [TOKENS-B.md](TOKENS-B.md).
The submodules row is specified in
[settings-project-defaults-section.md](settings-project-defaults-section.md).

## Original files read

- `apps/web/src/routes/_chat.settings.worktrees.tsx` → `WorktreesSettingsPanel`
- `apps/web/src/components/settings/WorktreesSettings.tsx` (81)
- `apps/web/src/components/settings/BranchNamingSettings.tsx`
- `apps/web/src/components/settings/StorageSettings.tsx` —
  `WorktreesDirectoryRow` (55–115), `WorktreeCleanupSection` (593–858),
  `RetentionControl`
- `apps/web/src/components/settings/ProjectDefaultsSettings.tsx` (`WorktreeSubmodulesRow`)
- `apps/web/src/components/settings/settingsSearch.ts`

Route path: `/settings/worktrees`. Scoped page (scope sentence shown).

## Component tree

```
SettingsPageContainer
├ SettingsSection id="worktree-creation"  "Creation"
│   ├ SettingsRow "Worktree location"   #storage-worktrees-location  (not in a project scope,
│   │                                    hidden unless every target has the capability)
│   ├ SettingsRow "Start from remote"   #start-from-origin
│   └ AdvancedSettings "Advanced"
│       └ SettingsRow "Submodules"      #worktree-submodules
├ SettingsSection id="worktree-branches" "Branches"
│   ├ SettingsRow "Worktree branch naming"  #worktree-branch-naming
│   ├ SettingsRow "Branch prefix"           (mode "Static prefix" only)
│   └ SettingsRow "Branch naming instructions" (mode "Custom instructions" only)
└ WorktreeCleanupSection → SettingsSection id="storage-worktrees"  "Cleanup"
    ├ SettingsRow "Automatic worktree cleanup"  (project scope only)
    ├ SettingsRow "Delete worktrees with deleted threads"
    ├ SettingsRow "Delete merged worktrees"
    ├ SettingsRow "Delete inactive worktrees"
    ├ SettingsRow "Delete settled worktrees"
    ├ SettingsRow "Delete unchanged worktrees"
    └ SettingsRow "Keep worktrees with local changes"  #storage-worktree-keep-when
```

## Rows

**Worktree location** — `serverScoped`, key `worktreesDirectory`. Hidden when any
connected target lacks the `worktreesDirectory` capability, and in a project
scope. `Input` with `aria-label` "Worktree location", autocapitalise off,
spellcheck off, placeholder **"Default"** (or "Mixed" when targets differ, field
blank). Pasted paths are normalised; the value commits on blur only when edited.
Description: `Folder where new worktrees are created, on any drive, such as
D:\worktrees or ~/worktrees. Existing worktrees stay where they are. Leave empty
to use the T3 home folder.` Reset `aria-label` "Reset worktree location to
default".

**Start from remote** — `ScopedSwitch`, key `newWorktreesStartFromOrigin`,
`aria-label` "Start new worktrees from remote by default". Description (note the
typographic apostrophe in "branch’s"): "Uses the latest commit of the base
branch’s tracked remote branch, even if its name differs. Otherwise uses the
same-named branch on origin. Uses your local branch if that remote branch is
missing." Reset `aria-label` "Reset new worktrees start from remote to default".

**Submodules** — the shared `WorktreeSubmodulesRow`, inside the Advanced fold.

**Worktree branch naming** — `serverScoped`, key `branchNamingMode`. Select
`size="sm"`, `aria-label` "Worktree branch naming", options **"Static prefix"**,
**"Semantic prefix"**, **"Custom instructions"**; trigger reads "Mixed" when
targets differ. Description: "Choose how new worktree branches are named from
your first message." In semantic mode the row adds a status line: "The model
chooses a prefix that describes the work, such as feat/add-search,
fix/login-timeout, or refactor/auth." Reset `aria-label` "Reset branch naming to
default".

**Branch prefix** — only in static mode. Text field, `aria-label` "Branch
prefix", commit-on-blur. Description: "For example, t3 or t3/ produces
t3/add-search. Leave empty for no prefix."

**Branch naming instructions** — only in custom mode. Multi-line field,
`aria-label` "Branch naming instructions". Description: "Appended to the naming
prompt. The model returns the complete branch name; no prefix or suffix is
added."

### Cleanup section

Three shapes:

1. **Project scope without the `projectWorktreeCleanup` capability:** a plain
   section holding an inline scope notice: "Update the selected machines to
   configure project worktree cleanup."
2. **No storage-cleanup support:** a plain section holding
   `StorageCleanupScopeNotice`.
3. **Normal:** the grouped section below.

**Automatic worktree cleanup** (project scope only) — Select `size="sm"`,
`aria-label` "Automatic worktree cleanup", options **"Inherit"**, **"Off"**,
**"Custom"**; trigger shows "Mixed" when targets differ. Description by value:
Off → "Keep this project's worktrees until you delete them manually."; Custom →
"Use these rules for this project."; Inherit → "Use each machine's worktree
cleanup settings." Choosing Custom switches the rows below to project rules.

The rule rows each use the shared `RetentionControl` (number + pluralised
"day"/"days" + switch, or the word "Off" + switch; see
`settings-maintenance.md`), except the last two:

| Title | Description |
| --- | --- |
| Delete worktrees with deleted threads | "Remove unused worktrees when active or archived threads are deleted. Worktrees with local changes are kept." |
| Delete merged worktrees | "Remove worktrees whose pull request is merged and whose commits are included in the default branch." |
| Delete inactive worktrees | "Remove worktrees after their threads have been inactive for this many days. Branches and thread history are kept." |
| Delete settled worktrees | "Remove worktrees this many days after their thread settles. Set 0 days to remove them at the next cleanup. Branches and thread history are kept." (minimum 0) |
| Delete unchanged worktrees | "Remove worktrees with no commits beyond the default branch." (switch only, `aria-label` "Delete unchanged worktrees") |

**Keep worktrees with local changes** — Select `size="sm"`, `aria-label` "Keep
worktrees with local changes", options **"Any local files"**, **"Uncommitted
changes"**, **"Edited tracked files"**; trigger shows "Mixed" when targets
differ. Description by value: any-local-files → "Includes ignored files, except
node_modules."; uncommitted-changes → "Deletes untracked and ignored files,
including .env."; tracked-changes → "Keeps edits and untracked files. Deletes
ignored files, including .env."

## States

- **Mixed machines:** each rule row's status line reads "Mixed across selected
  machines"; selects show "Mixed".
- **Offline target:** the settled-worktrees row's status can read "Offline
  machines will not get this setting".
- **Project scope:** the location row disappears, the cleanup rows write project
  rules under a "Custom" mode, and the policy lock path widens to the whole
  `worktreeCleanup` record.
- **Capability missing:** location row hidden; cleanup section reduced to a
  notice (two variants above).
- **Managed / no permission / disconnected:** the standard inert overlays.
- Conditional rows: "Branch prefix" and "Branch naming instructions" appear only
  in their mode and never together.

## Data

Settings keys: `worktreesDirectory`, `newWorktreesStartFromOrigin`,
`worktreeSubmodules`, `branchNamingMode`, `branchNamePrefix`,
`branchNamingInstructions`, `worktreeCleanup` (project rules: mode + rules) and
the machine-level `storageCleanup` worktree rules. Capabilities read:
`worktreesDirectory`, `projectWorktreeCleanup`, plus storage-cleanup support.
No page-level RPC tag.

## Checklist

1. Three sections: "Creation", "Branches", "Cleanup".
2. Location row hidden in a project scope and when the capability is missing;
   placeholder reads "Default" (or "Mixed").
3. Submodules row sits inside an "Advanced" fold.
4. Branch naming shows three options and adds the semantic status sentence only
   in semantic mode.
5. Exactly one of "Branch prefix" / "Branch naming instructions" shows, by mode.
6. "Automatic worktree cleanup" row appears only in a project scope, with
   Inherit / Off / Custom and a per-value description.
7. Five rule rows in the order given, each with the number+days+switch control.
8. "Delete settled worktrees" accepts 0 days.
9. "Keep worktrees with local changes" has three options and a per-value
   description.
10. Mixed machines show the "Mixed across selected machines" status.
11. Scope sentence present.
