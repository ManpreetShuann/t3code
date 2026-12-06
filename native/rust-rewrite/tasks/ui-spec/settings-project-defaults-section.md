# Shared section: project defaults and overrides

`ProjectDefaultsSettings` renders one `SettingsSection` on four settings pages,
with a `category` prop deciding its title and rows. Specified once here;
`settings-threads.md`, `settings-projects.md`, `settings-source-control.md` and
`settings-worktrees.md` reference it.

## Original files read

- `apps/web/src/components/settings/ProjectDefaultsSettings.tsx` (619)
- `apps/web/src/components/settings/ProjectDefaultsSettings.logic.ts`
- `apps/web/src/components/chat/runtimeModeConfig.ts` (permission labels, icons)
- `apps/web/src/components/BranchToolbar.logic.ts` (workspace and submodule labels)
- `apps/web/src/components/settings/scopedSettings.ts` (mixed/source resolution)

## Section by category

| `category` | Section id | Section title | Rows, in order |
| --- | --- | --- | --- |
| `general` | `project-defaults` | **"New threads"** | Model, Fallback model, Permissions, Automatically pull, (host-dependent) agent credit lines, (one more host row) |
| `project` | `project-defaults` | **"New threads"** | Model, Fallback model, Workspace |
| `source-control` | `source-control-defaults` | **"Repositories"** | the source-control rows (see `settings-source-control.md`) |

Every row is `serverScoped`, so the inert/managed/permission overlays in
[settings.md](settings.md) apply, and each carries the inheritance marker.

## Rows

**Model** — row id `default-model`, title **"Model"**. Control: a
`ProviderModelPicker` and, when a single model is resolved and no provider note
blocks it, a `TraitsPicker` beside it; both use
`SETTINGS_PICKER_TRIGGER_CLASSNAME` (bordered like the selects next to them:
`--input` border, `--background` fill, `dark:--input/32`, chevron at 70% opacity,
stroke 1.75). The pair sits in a wrapping, right-aligned flex row with 6px gaps.

Descriptions, by scope:
- project or checkout scope: "Model for new threads in this project."
- otherwise, when the model was resolved automatically: "Default model for new
  threads, selected automatically. Projects can override it."
- otherwise: "Default model for new threads. Projects can override it."

Status line (the `status` slot, 12px `--muted-foreground` under the
description), when the targets disagree:
- automatic: "Automatic defaults differ. Select one environment or choose a
  shared model to edit effort."
- otherwise: "Defaults differ. Select one environment or choose a shared model
  to edit effort."
Otherwise the status carries the provider note or the reason effort is disabled.

Trigger labels in place of a model name: "Automatic (mixed)" when the automatic
defaults differ, "Mixed" when plain values differ. With no model at all the
control is text, not a picker: "Mixed" or **"No providers available"** (14px
`--muted-foreground`).

A model the target cannot use raises a toast: title **"Default model not
saved"**, description = the disabled reason. Opening provider setup from the
picker navigates to `/settings/providers?environmentId=…&instanceId=…`.

**Fallback model** — row id `fallback-model`, title **"Fallback model"**; only
outside a project scope (`environmentOnly`). Description: "Used for new threads
when the default model's provider is out of usage." Same picker, `aria-label`
"Fallback model"; trigger label "None" when unset, "Mixed" when targets differ.

**Permissions** — row id `default-permissions`, title **"Permissions"**. Select
`size="sm"`, `aria-label` "Default permissions". The trigger shows the current
mode's 14px icon in `--muted-foreground` (hidden while mixed) and its label.
Items are at least 256px wide (`min-w-64`), each with icon, label and
description:

| Value | Label | Description | Icon |
| --- | --- | --- | --- |
| `approval-required` | Supervised | "Ask before commands and file changes." | `Lock` |
| `auto-accept-edits` | Auto-accept edits | "Auto-approve edits, ask before other actions." | `PenLine` |
| `auto` | Auto | "Supported providers approve routine actions; others still ask." | `ShieldCheck` |
| `full-access` | Full access | "Allow commands and edits without prompts." | `ShieldOff` |

An item an administrator's policy forbids is **disabled** and carries that
policy's denial message. Descriptions by scope: "Permissions for new threads in
this project." / "Default permissions for new threads. Projects can override
them." Reset `aria-label`: "Reset default permissions to default".

**Workspace** — row id from `new-threads`, title **"Workspace"** (category
`project` only). Select `size="sm"`, `aria-label` "Default workspace". Options
"Current checkout" (`local`) and "New worktree" (`worktree"`). Descriptions:
"Where new threads in this project start." / "Where new threads start. Projects
and their t3.json can override it." Trigger text falls back to "Unavailable"
(nothing connected) or "Mixed".

**Worktree submodules** — row id `worktree-submodules`, exported separately and
used by `settings-worktrees.md`. Select `size="sm"`, `aria-label` "Worktree
submodules". Options "Recursive", "Top level only", "Skip". Descriptions: "How
new worktrees in this project populate git submodules." / "How new worktrees
populate git submodules. Projects and their t3.json can override it." Trigger
fallbacks "Unavailable" / "Mixed".

**Automatically pull** (category `general`) — title **"Automatically pull"**; see
`settings-source-control.md` for its description and control, which that page
also renders.

## States

- **No connected environment:** every control reads "Unavailable" or, for the
  model row, "No providers available", and the inert wrapper carries the
  reconnect tooltip from settings.md.
- **Mixed targets:** value is `null`, the trigger reads "Mixed" (or "Automatic
  (mixed)"), the inheritance marker shows "Mixed across selected environments",
  and the reset arrow clears the override on every target.
- **Project override present:** marker reads "Overridden for this project", reset
  tooltip becomes "Reset to inherited value".
- **t3.json value:** marker reads "Inherited from the repository's t3.json" and
  there is no reset.
- **Managed:** control inert at 50%, tooltip "Managed by `<organization>`."

## Data

Keys: `defaultModelSelection`, `fallbackModelSelection`, `defaultRuntimeMode`,
`defaultThreadEnvMode`, `worktreeSubmodules` (plus the source-control keys on
that page). All are `ServerSettings` keys written through
`useUpdateScopedSettings`, per target, and resolved for display through
`resolveProjectSettings`. Model availability comes from the environment's
provider list (`useEnvironmentProviders`), not from a settings read.
